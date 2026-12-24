//! Schedules attempts while Node owns the outbox and its effect executor.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::{StreamExt, stream};
use ortres_protocol::Failure;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use crate::vcs_branch::ChunkStream;

const SLOTS: usize = 4;
const SLOT_WAIT: Duration = Duration::from_secs(30);
const LIVENESS_POLL_MS: i64 = 30_000;

pub enum Outcome {
    Worked,
    Idle(Option<i64>),
    Failed,
}

pub struct Schedule {
    running: AtomicBool,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Outcome>>>,
    wake: watch::Sender<()>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            running: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            wake: watch::channel(()).0,
        }
    }
}

impl Schedule {
    fn pending(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<Outcome>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start(self: &Arc<Self>) -> ChunkStream {
        if self.running.swap(true, Ordering::AcqRel) {
            return stream::once(async {
                Err(Failure::Die(json!("Effect scheduler already connected")))
            })
            .boxed();
        }
        let (send, receive) = mpsc::channel(SLOTS);
        let mut slots = JoinSet::new();
        for _ in 0..SLOTS {
            let schedule = self.clone();
            let permits = send.clone();
            slots.spawn(async move { schedule.run_slot(permits).await });
        }
        // Drop the tasks before releasing the connection's scheduler lease.
        let worker = (slots, Connection(self.clone()));
        stream::unfold((receive, worker), |(mut receive, worker)| async move {
            let id = receive.recv().await?;
            Some((Ok(vec![json!({"id": id})]), (receive, worker)))
        })
        .boxed()
    }

    pub fn finish(&self, id: u64, result: Outcome) {
        if let Some(sender) = self.pending().remove(&id) {
            let _ = sender.send(result);
        }
    }

    pub fn wake(&self) {
        self.wake.send_replace(());
    }

    async fn run_slot(&self, permits: mpsc::Sender<u64>) {
        let mut wake = self.wake.subscribe();
        loop {
            wake.borrow_and_update();
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (send, receive) = oneshot::channel();
            self.pending().insert(id, send);
            let pending = Attempt { schedule: self, id };
            if permits.send(id).await.is_err() {
                break;
            }
            let outcome = tokio::time::timeout(SLOT_WAIT, receive).await;
            drop(pending);
            match outcome {
                // A slow execution still holds its own outbox lease in Node.
                Err(_) | Ok(Ok(Outcome::Worked)) => tokio::task::yield_now().await,
                Ok(Ok(Outcome::Idle(deadline))) => {
                    let now = crate::owned_tables::now_millis();
                    let delay = deadline.map_or(LIVENESS_POLL_MS, |when| {
                        let remaining = when.saturating_sub(now);
                        if remaining <= 0 {
                            25
                        } else {
                            remaining.min(LIVENESS_POLL_MS)
                        }
                    });
                    tokio::select! {
                        _ = wake.changed() => {}
                        () = tokio::time::sleep(Duration::from_millis(delay as u64)) => {}
                    }
                }
                Ok(Ok(Outcome::Failed) | Err(_)) => {
                    tokio::time::sleep(Duration::from_secs(1)).await
                }
            }
        }
    }
}

struct Connection(Arc<Schedule>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

struct Attempt<'a> {
    schedule: &'a Schedule,
    id: u64,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.schedule.pending().remove(&self.id);
    }
}
