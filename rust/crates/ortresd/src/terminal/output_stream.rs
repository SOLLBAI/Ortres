#![allow(dead_code)]

//! `terminalOutputStream` of apps/server/src/terminal/OutputProtocol.ts: what a terminal sends one
//! client, in batches, and started over from a fresh snapshot when the client falls too far behind.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{StreamExt, stream};
use ortres_protocol::{ChunkStream, Failure, StreamWindow};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

use crate::output_protocol::{
    MAX_PENDING_BYTES, OUTPUT_WINDOW_NANOS, chunk_size, is_full, queued_size,
};

/// The window of `terminal.attach` and `terminal.observe`: `withOutputWindow`.
pub const OUTPUT_WINDOW: StreamWindow = StreamWindow {
    size_of: chunk_size,
    is_full,
};

/// Called while the terminals are locked, so it may only queue.
pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;
/// Dropping it unsubscribes.
pub type Subscription = Box<dyn Send>;
pub type Subscribe =
    Box<dyn Fn(Listener) -> BoxFuture<'static, Result<Subscription, Failure>> + Send + Sync>;

#[derive(Default)]
struct Pending {
    events: VecDeque<(Value, usize)>,
    queued: usize,
    /// Pending events other than output; any of them flushes the window early.
    lifecycle: usize,
    overflowed: bool,
    /// Tells the current subscription's events from those of one already given up.
    generation: u64,
    subscription: Option<Subscription>,
}

impl Pending {
    /// Forgets the subscription and its events. The caller drops what this returns, but not in a
    /// listener, where the terminals are locked.
    #[must_use]
    fn release(&mut self) -> Option<Subscription> {
        self.generation += 1;
        self.events.clear();
        self.queued = 0;
        self.lifecycle = 0;
        self.subscription.take()
    }

    fn is_urgent(&self) -> bool {
        self.lifecycle > 0 || self.queued >= MAX_PENDING_BYTES
    }

    fn take_batch(&mut self) -> Vec<Value> {
        let mut bytes = 0;
        let mut batch = Vec::new();
        while let Some((_, size)) = self.events.front() {
            if !batch.is_empty() && bytes + size > MAX_PENDING_BYTES {
                break;
            }
            let Some((event, size)) = self.events.pop_front() else {
                break;
            };
            bytes += size;
            if !is_output(&event) {
                self.lifecycle -= 1;
            }
            batch.push(event);
        }
        self.queued -= bytes;
        batch
    }
}

fn is_output(event: &Value) -> bool {
    event["type"] == "output"
}

struct Shared {
    pending: Mutex<Pending>,
    ready: Notify,
    max_queued: usize,
    runtime: Handle,
}

impl Shared {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receive(&self, generation: u64, event: &Value) {
        let mut pending = self.pending();
        if generation != pending.generation {
            return;
        }
        let was_empty = pending.events.is_empty();
        let size = queued_size(event);
        pending.events.push_back((event.clone(), size));
        pending.queued += size;
        if !is_output(event) {
            pending.lifecycle += 1;
        }
        // A single snapshot must fit even when history fills the budget.
        let first = pending.events.front().map_or(0, |(_, size)| *size);
        if pending.queued - first > self.max_queued {
            pending.overflowed = true;
            if let Some(subscription) = pending.release() {
                self.runtime.spawn(async move { drop(subscription) });
            }
        }
        // The current or next pull handles the pending output deadline.
        if was_empty || pending.overflowed || pending.is_urgent() {
            self.ready.notify_one();
        }
    }

    async fn listen(self: &Arc<Self>, from: &Subscribe) -> Result<(), Failure> {
        let (generation, given_up) = {
            let mut pending = self.pending();
            let given_up = pending.release();
            (pending.generation, given_up)
        };
        drop(given_up);
        let shared = Arc::clone(self);
        let subscription = from(Arc::new(move |event| shared.receive(generation, event))).await?;
        let mut pending = self.pending();
        // Overflow may come before the subscription does.
        let unused = if generation == pending.generation {
            pending.subscription.replace(subscription)
        } else {
            Some(subscription)
        };
        drop(pending);
        drop(unused);
        Ok(())
    }
}

type Queued = (VecDeque<(Value, usize)>, usize);

/// Events for a reader that acts on them. Past `maximum` bytes the oldest output is dropped: what
/// a command printed last stays, and so does how each terminal ended.
pub struct EventQueue {
    pending: Mutex<Queued>,
    ready: Notify,
    maximum: usize,
}

impl EventQueue {
    pub fn new(maximum: usize) -> Self {
        Self {
            pending: Mutex::default(),
            ready: Notify::new(),
            maximum,
        }
    }

    fn pending(&self) -> MutexGuard<'_, Queued> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn put(&self, event: &Value) {
        let mut pending = self.pending();
        let (events, queued) = &mut *pending;
        let size = queued_size(event);
        events.push_back((event.clone(), size));
        *queued += size;
        if *queued > self.maximum {
            // Half, so that a flood does not walk the whole queue for each event.
            shorten(events, self.maximum / 2);
            *queued = events.iter().map(|(_, size)| size).sum();
        }
        drop(pending);
        self.ready.notify_one();
    }

    fn take(&self) -> Vec<Value> {
        let mut pending = self.pending();
        let (events, queued) = &mut *pending;
        let (mut batch, mut bytes) = (Vec::new(), 0);
        while let Some((event, size)) = events.pop_front() {
            if !batch.is_empty() && bytes + size > MAX_PENDING_BYTES {
                events.push_front((event, size));
                break;
            }
            bytes += size;
            batch.push(event);
        }
        *queued -= bytes;
        batch
    }

    pub async fn next(&self) -> Vec<Value> {
        loop {
            let batch = self.take();
            if !batch.is_empty() {
                return batch;
            }
            self.ready.notified().await;
        }
    }
}

/// Leaves the newest event of each kind of every terminal, and the newest `target` bytes of output.
fn shorten(events: &mut VecDeque<(Value, usize)>, target: usize) {
    let mut seen = HashSet::new();
    let mut output = 0;
    let newest_first = events.drain(..).rev().filter(|(event, size)| {
        if is_output(event) {
            let is_newest = output == 0;
            output += size;
            return is_newest || output <= target;
        }
        let field = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
        seen.insert((field("threadId"), field("terminalId"), field("type")))
    });
    let mut kept: Vec<_> = newest_first.collect();
    kept.reverse();
    events.extend(kept);
}

enum Next {
    Batch(Vec<Value>),
    Overflowed,
    Wait(Option<Instant>),
}

struct Puller {
    shared: Arc<Shared>,
    subscribe: Option<Subscribe>,
    resync: Option<Subscribe>,
    deadline: Option<Instant>,
}

impl Drop for Puller {
    fn drop(&mut self) {
        let subscription = self.shared.pending().release();
        drop(subscription);
    }
}

impl Puller {
    fn next(&mut self) -> Next {
        let mut pending = self.shared.pending();
        if std::mem::take(&mut pending.overflowed) {
            return Next::Overflowed;
        }
        if pending.events.is_empty() {
            return Next::Wait(None);
        }
        let now = Instant::now();
        let early = self.deadline.filter(|deadline| now < *deadline);
        if early.is_some() && !pending.is_urgent() {
            return Next::Wait(early);
        }
        self.deadline = Some(now + Duration::from_nanos(OUTPUT_WINDOW_NANOS));
        Next::Batch(pending.take_batch())
    }

    /// `None` ends the stream.
    async fn pull(&mut self) -> Option<Result<Vec<Value>, Failure>> {
        if let Some(subscribe) = self.subscribe.take()
            && let Err(failure) = self.shared.listen(&subscribe).await
        {
            return Some(Err(failure));
        }
        loop {
            match self.next() {
                Next::Batch(batch) => return Some(Ok(batch)),
                Next::Overflowed => {
                    let resync = self.resync.as_ref()?;
                    if let Err(failure) = self.shared.listen(resync).await {
                        return Some(Err(failure));
                    }
                }
                Next::Wait(None) => self.shared.ready.notified().await,
                Next::Wait(Some(deadline)) => {
                    let _ = timeout_at(deadline, self.shared.ready.notified()).await;
                }
            }
        }
    }
}

/// Subscribes with `subscribe`, and once more than `max_queued` bytes wait, again with `resync`.
/// Without a `resync` the stream ends there.
pub fn terminal_output_stream(
    subscribe: Subscribe,
    resync: Option<Subscribe>,
    max_queued: usize,
) -> ChunkStream {
    let puller = Puller {
        shared: Arc::new(Shared {
            pending: Mutex::default(),
            ready: Notify::new(),
            max_queued,
            runtime: Handle::current(),
        }),
        subscribe: Some(subscribe),
        resync,
        deadline: None,
    };
    stream::unfold(Some(puller), |puller| async move {
        let mut puller = puller?;
        let batch = puller.pull().await?;
        let rest = batch.is_ok().then_some(puller);
        Some((batch, rest))
    })
    .boxed()
}

#[cfg(test)]
#[path = "output_stream_tests.rs"]
mod tests;
