//! Client side of the protocol: calls, streams with automatic `Ack`, pings, and
//! frame parts joined back together.

use crate::frame::{FrameJoiner, decode_frame};
use crate::message::{CauseReason, Exit, FromClient, FromServer, Request, RequestId};
use futures::{Sink, SinkExt, Stream, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CallError {
    #[error("request failed: {0}")]
    Fail(Value),
    #[error("request died: {0}")]
    Die(Value),
    #[error("request was interrupted")]
    Interrupted,
    #[error("server sent a defect: {0}")]
    Defect(Value),
    #[error("connection closed")]
    Disconnected,
}

impl CallError {
    fn from_exit_failure(reasons: &[CauseReason]) -> Self {
        // A typed failure wins over defects, and defects over interruption.
        let fail = reasons.iter().find_map(|reason| match reason {
            CauseReason::Fail(error) => Some(Self::Fail(error.clone())),
            _ => None,
        });
        let die = || {
            reasons.iter().find_map(|reason| match reason {
                CauseReason::Die(defect) => Some(Self::Die(defect.clone())),
                _ => None,
            })
        };
        fail.or_else(die).unwrap_or(Self::Interrupted)
    }
}

enum Command {
    Call {
        request: Request,
        reply: oneshot::Sender<Result<Value, CallError>>,
    },
    Subscribe {
        request: Request,
        chunks: mpsc::UnboundedSender<Result<Value, CallError>>,
    },
    Cancel(RequestId),
}

enum Pending {
    Call(oneshot::Sender<Result<Value, CallError>>),
    Stream(mpsc::UnboundedSender<Result<Value, CallError>>),
}

#[derive(Clone)]
pub struct Client {
    commands: mpsc::UnboundedSender<Command>,
    next_id: Arc<AtomicU64>,
}

#[derive(Clone, Debug, Default)]
pub struct ClientOptions {
    /// Send `Ping` on this interval.
    pub ping: Option<Duration>,
}

impl Client {
    /// Returns the client and the future that drives the connection; run it on
    /// the runtime. It ends when the transport closes, failing pending calls.
    pub fn connect<I, O>(
        incoming: I,
        outgoing: O,
        options: ClientOptions,
    ) -> (Self, impl Future<Output = ()>)
    where
        I: Stream<Item = String> + Unpin,
        O: Sink<String> + Unpin,
    {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let client = Self {
            commands,
            next_id: Arc::new(AtomicU64::new(0)),
        };
        (client, drive(incoming, outgoing, command_rx, options))
    }

    fn request(&self, tag: &str, payload: Value) -> Request {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        Request {
            id: RequestId::String(id.to_string()),
            tag: tag.to_string(),
            payload,
            headers: Vec::new(),
            is_notification: false,
            discard: false,
        }
    }

    pub async fn call(&self, tag: &str, payload: Value) -> Result<Value, CallError> {
        let (reply, response) = oneshot::channel();
        let request = self.request(tag, payload);
        self.commands
            .send(Command::Call { request, reply })
            .map_err(|_| CallError::Disconnected)?;
        response.await.unwrap_or(Err(CallError::Disconnected))
    }

    /// Streams values one by one. Dropping the subscription interrupts the request.
    pub fn subscribe(&self, tag: &str, payload: Value) -> Subscription {
        let (chunks, receiver) = mpsc::unbounded_channel();
        let request = self.request(tag, payload);
        let id = request.id.clone();
        let _ = self.commands.send(Command::Subscribe { request, chunks });
        Subscription {
            id,
            receiver,
            commands: self.commands.clone(),
            finished: false,
        }
    }
}

pub struct Subscription {
    id: RequestId,
    receiver: mpsc::UnboundedReceiver<Result<Value, CallError>>,
    commands: mpsc::UnboundedSender<Command>,
    finished: bool,
}

impl Stream for Subscription {
    type Item = Result<Value, CallError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let poll = self.receiver.poll_recv(cx);
        if let Poll::Ready(None) = poll {
            self.finished = true;
        }
        poll
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.commands.send(Command::Cancel(self.id.clone()));
        }
    }
}

async fn drive<I, O>(
    mut incoming: I,
    mut outgoing: O,
    mut commands: mpsc::UnboundedReceiver<Command>,
    options: ClientOptions,
) where
    I: Stream<Item = String> + Unpin,
    O: Sink<String> + Unpin,
{
    let mut pending: HashMap<RequestId, Pending> = HashMap::new();
    let mut joiner = FrameJoiner::default();
    let mut ping = options.ping.map(|every| {
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval
    });
    'connection: loop {
        let mut send: Vec<FromClient> = Vec::new();
        tokio::select! {
            frame = incoming.next() => {
                let Some(frame) = frame else { break 'connection };
                let whole = joiner.push(&frame);
                let Ok(messages) = decode_frame(&whole) else { continue };
                for message in messages {
                    match FromServer::decode(&message) {
                        Some(FromServer::Chunk { request_id, values }) => {
                            if let Some(Pending::Stream(chunks)) = pending.get(&request_id) {
                                for value in values {
                                    let _ = chunks.send(Ok(value));
                                }
                                send.push(FromClient::Ack(request_id));
                            }
                        }
                        Some(FromServer::Exit { request_id, exit }) => {
                            match (pending.remove(&request_id), exit) {
                                (Some(Pending::Call(reply)), Exit::Success(value)) => {
                                    let _ = reply.send(Ok(value));
                                }
                                (Some(Pending::Call(reply)), Exit::Failure(reasons)) => {
                                    let _ = reply.send(Err(CallError::from_exit_failure(&reasons)));
                                }
                                (Some(Pending::Stream(chunks)), Exit::Failure(reasons)) => {
                                    let _ = chunks.send(Err(CallError::from_exit_failure(&reasons)));
                                }
                                // A finished stream ends when its sender drops.
                                (Some(Pending::Stream(_)), Exit::Success(_)) | (None, _) => {}
                            }
                        }
                        // A defect frame fails every pending request, as in effect's client.
                        Some(FromServer::Defect(defect)) => {
                            for (_, request) in pending.drain() {
                                fail(request, CallError::Defect(defect.clone()));
                            }
                        }
                        Some(FromServer::Pong) | None => {}
                    }
                }
            }
            command = commands.recv() => match command {
                Some(Command::Call { request, reply }) => {
                    pending.insert(request.id.clone(), Pending::Call(reply));
                    send.push(FromClient::Request(request));
                }
                Some(Command::Subscribe { request, chunks }) => {
                    pending.insert(request.id.clone(), Pending::Stream(chunks));
                    send.push(FromClient::Request(request));
                }
                Some(Command::Cancel(id)) => {
                    if pending.remove(&id).is_some() {
                        send.push(FromClient::Interrupt(id));
                    }
                }
                None => break 'connection,
            },
            _ = async {
                match ping.as_mut() {
                    Some(interval) => { interval.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => send.push(FromClient::Ping),
        }
        for message in send {
            if outgoing.send(message.encode().to_string()).await.is_err() {
                break 'connection;
            }
        }
    }
    for (_, request) in pending.drain() {
        fail(request, CallError::Disconnected);
    }
}

fn fail(request: Pending, error: CallError) {
    match request {
        Pending::Call(reply) => {
            let _ = reply.send(Err(error));
        }
        Pending::Stream(chunks) => {
            let _ = chunks.send(Err(error));
        }
    }
}
