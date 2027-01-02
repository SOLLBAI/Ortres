//! `terminalOutputStream` of apps/server/src/terminal/OutputProtocol.ts: what a terminal sends one
//! client, in batches, and started over from a fresh snapshot when the client falls too far behind.

use std::collections::VecDeque;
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

pub type BehindCallback = Arc<dyn Fn(bool) + Send + Sync>;

struct Shared {
    pending: Mutex<Pending>,
    ready: Notify,
    max_queued: usize,
    runtime: Handle,
    on_behind: Option<BehindCallback>,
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
            if let Some(on_behind) = &self.on_behind {
                on_behind(true);
            }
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
        if let Some(on_behind) = &self.shared.on_behind {
            on_behind(false);
        }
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
                    if let Some(on_behind) = &self.shared.on_behind {
                        on_behind(false);
                    }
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
    terminal_output_stream_with_behind(subscribe, resync, max_queued, None)
}

pub fn terminal_output_stream_with_behind(
    subscribe: Subscribe,
    resync: Option<Subscribe>,
    max_queued: usize,
    on_behind: Option<BehindCallback>,
) -> ChunkStream {
    let puller = Puller {
        shared: Arc::new(Shared {
            pending: Mutex::default(),
            ready: Notify::new(),
            max_queued,
            runtime: Handle::current(),
            on_behind,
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
