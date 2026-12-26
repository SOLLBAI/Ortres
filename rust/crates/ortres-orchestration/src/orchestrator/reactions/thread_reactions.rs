use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use futures::future::BoxFuture;

use crate::orchestrator::scope::ScopeRef;

type Reaction = BoxFuture<'static, ()>;

/// The reactions that wait, by thread. A thread is in here while its [`Line`] exists.
type Waiting = Arc<Mutex<HashMap<String, VecDeque<Reaction>>>>;

fn lock(waiting: &Waiting) -> MutexGuard<'_, HashMap<String, VecDeque<Reaction>>> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `KeyedLock.makeRunner`: one thread's reactions run one at a time, in the order of the calls of
/// [`Self::run`]. It gives a reaction its place itself, because a spawned task starts in no fixed
/// order, and because a first poll can end before it reaches a lock.
pub(super) struct ThreadReactions {
    fibers: ScopeRef,
    waiting: Waiting,
}

impl ThreadReactions {
    pub(super) fn new(fibers: ScopeRef) -> Self {
        Self {
            fibers,
            waiting: Waiting::default(),
        }
    }

    pub(super) fn run(&self, thread_id: &str, reaction: impl Future<Output = ()> + Send + 'static) {
        {
            let mut waiting = lock(&self.waiting);
            if let Some(line) = waiting.get_mut(thread_id) {
                line.push_back(reaction.boxed());
                return;
            }
            let line = VecDeque::from([reaction.boxed()]);
            waiting.insert(thread_id.to_owned(), line);
        }
        let mut line = Line {
            thread_id: thread_id.to_owned(),
            waiting: Arc::clone(&self.waiting),
            is_open: true,
        };
        self.fibers.fork(async move {
            while let Some(reaction) = line.next() {
                if AssertUnwindSafe(reaction).catch_unwind().await.is_err() {
                    tracing::warn!(line.thread_id, "Failed to react to a stored event");
                }
            }
        });
    }
}

/// The reactions of one thread, for the fiber that runs them.
struct Line {
    thread_id: String,
    waiting: Waiting,
    is_open: bool,
}

impl Line {
    /// Closes the line when nothing waits, so that the next reaction opens another.
    fn next(&mut self) -> Option<Reaction> {
        let mut waiting = lock(&self.waiting);
        let reaction = waiting.get_mut(&self.thread_id)?.pop_front();
        if reaction.is_none() {
            waiting.remove(&self.thread_id);
            self.is_open = false;
        }
        reaction
    }
}

impl Drop for Line {
    /// The scope can end the fiber early. What still waits holds the orchestrator, so it goes too.
    fn drop(&mut self) {
        if self.is_open {
            let ended = lock(&self.waiting).remove(&self.thread_id);
            drop(ended);
        }
    }
}

#[cfg(test)]
mod tests;
