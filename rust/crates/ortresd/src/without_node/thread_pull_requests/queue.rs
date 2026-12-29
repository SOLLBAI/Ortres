//! The requests of the discovery, one at a time (`makeDrainableWorker`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// All threads. `backfill` also takes settled ones, once at the start.
    Sweep {
        backfill: bool,
    },
    Thread {
        id: String,
        refresh: bool,
    },
}

enum Next {
    Sweep { backfill: bool },
    Thread(String),
}

#[derive(Default)]
struct Waiting {
    order: VecDeque<Next>,
    /// Whether each waiting thread is to be read afresh. At most one request per thread, so that the events of a turn's end share one lookup.
    threads: HashMap<String, bool>,
}

pub struct Requests {
    waiting: Mutex<Waiting>,
    /// Requests that are not done yet.
    open: watch::Sender<usize>,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            waiting: Mutex::default(),
            open: watch::Sender::new(0),
        }
    }
}

impl Requests {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn sweep(&self, backfill: bool) {
        self.waiting().order.push_back(Next::Sweep { backfill });
        self.open.send_modify(|open| *open += 1);
    }

    /// Joins a request for the thread that has not started. One that comes after the start waits,
    /// so that later changes at the host are still read.
    pub fn thread(&self, id: &str, refresh: bool) {
        let mut waiting = self.waiting();
        if let Some(queued) = waiting.threads.get_mut(id) {
            *queued |= refresh;
            return;
        }
        waiting.threads.insert(id.to_owned(), refresh);
        waiting.order.push_back(Next::Thread(id.to_owned()));
        drop(waiting);
        self.open.send_modify(|open| *open += 1);
    }

    fn take(&self) -> Option<Request> {
        let mut waiting = self.waiting();
        Some(match waiting.order.pop_front()? {
            Next::Thread(id) => {
                let refresh = waiting.threads.remove(&id).unwrap_or(false);
                Request::Thread { id, refresh }
            }
            Next::Sweep { backfill } => Request::Sweep { backfill },
        })
    }

    /// Only for the one who then calls [`Self::done`], before it asks for another.
    pub async fn next(&self) -> Request {
        let mut open = self.open.subscribe();
        loop {
            if let Some(request) = self.take() {
                return request;
            }
            // The sender is in `self`.
            let _ = open.wait_for(|open| *open > 0).await;
        }
    }

    pub fn done(&self) {
        self.open.send_modify(|open| *open -= 1);
    }

    pub async fn drained(&self) {
        let _ = self.open.subscribe().wait_for(|open| *open == 0).await;
    }
}
