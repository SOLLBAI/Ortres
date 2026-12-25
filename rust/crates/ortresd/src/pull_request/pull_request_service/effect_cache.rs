#![allow(dead_code)]

//! `Cache.makeWith` as `PullRequestService.ts` uses it: concurrent reads of a key share one
//! lookup, which stops once nobody waits for it, and the least recently read entry leaves first.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use futures::FutureExt;
use futures::future::Shared;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use super::caller_context::fork;
use super::verdict_labels::operation_error;

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Read<V> = Result<V, Value>;

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running lookup; the entry holds it weakly and each reader strongly.
struct Flight<V> {
    task: AbortHandle,
    answer: Shared<oneshot::Receiver<Read<V>>>,
}

impl<V> Drop for Flight<V> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum Slot<V> {
    Done { value: V, expires_at: i64 },
    Pending(Weak<Flight<V>>),
}

struct Entry<V> {
    id: u64,
    slot: Slot<V>,
}

struct Entries<V> {
    next_id: u64,
    held: IndexMap<String, Entry<V>>,
}

pub struct Cache<V> {
    capacity: usize,
    clock: Clock,
    entries: Mutex<Entries<V>>,
}

impl<V: Clone + Send + Sync + 'static> Cache<V> {
    pub fn new(capacity: usize, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            clock,
            entries: Mutex::new(Entries {
                next_id: 0,
                held: IndexMap::new(),
            }),
        })
    }

    fn live(entry: &Entry<V>, now: i64) -> bool {
        match &entry.slot {
            Slot::Done { expires_at, .. } => now < *expires_at,
            Slot::Pending(flight) => flight.strong_count() > 0,
        }
    }

    fn trim(&self, entries: &mut Entries<V>) {
        while entries.held.len() > self.capacity {
            entries.held.shift_remove_index(0);
        }
    }

    /// `Cache.get`. `time_to_live` answers milliseconds for a value; zero and a failure are not
    /// kept.
    pub async fn get<F>(
        self: &Arc<Self>,
        key: &str,
        time_to_live: impl FnOnce(&V) -> i64 + Send + 'static,
        lookup: impl FnOnce() -> F,
    ) -> Read<V>
    where
        F: Future<Output = Read<V>> + Send + 'static,
    {
        let flight = {
            let mut entries = lock(&self.entries);
            let now = (self.clock)();
            let held = entries.held.shift_remove(key);
            match held.filter(|entry| Self::live(entry, now)) {
                Some(Entry {
                    id,
                    slot: Slot::Done { value, expires_at },
                }) => {
                    let answer = value.clone();
                    entries.held.insert(
                        key.to_owned(),
                        Entry {
                            id,
                            slot: Slot::Done { value, expires_at },
                        },
                    );
                    return Ok(answer);
                }
                Some(Entry {
                    id,
                    slot: Slot::Pending(flight),
                }) => match flight.upgrade() {
                    Some(running) => {
                        let slot = Slot::Pending(flight);
                        entries.held.insert(key.to_owned(), Entry { id, slot });
                        running
                    }
                    None => self.start(&mut entries, key, time_to_live, lookup()),
                },
                None => self.start(&mut entries, key, time_to_live, lookup()),
            }
        };
        let answer = flight.answer.clone().await;
        // A held flight is never aborted, so only a lookup that panicked leaves no answer.
        answer.unwrap_or_else(|_| {
            Err(operation_error(
                "cache",
                "The read stopped before it answered.",
            ))
        })
    }

    fn start(
        self: &Arc<Self>,
        entries: &mut Entries<V>,
        key: &str,
        time_to_live: impl FnOnce(&V) -> i64 + Send + 'static,
        lookup: impl Future<Output = Read<V>> + Send + 'static,
    ) -> Arc<Flight<V>> {
        entries.next_id += 1;
        let id = entries.next_id;
        let (sender, receiver) = oneshot::channel();
        let cache = Arc::clone(self);
        let owned_key = key.to_owned();
        let task = fork(async move {
            let answer = lookup.await;
            let time_to_live = answer.as_ref().map_or(0, time_to_live);
            cache.settle(&owned_key, id, time_to_live, &answer);
            // No reader is left to take the answer when this fails.
            let _ = sender.send(answer);
        });
        let flight = Arc::new(Flight {
            task: task.abort_handle(),
            answer: receiver.shared(),
        });
        let slot = Slot::Pending(Arc::downgrade(&flight));
        entries.held.insert(key.to_owned(), Entry { id, slot });
        self.trim(entries);
        flight
    }

    fn settle(&self, key: &str, id: u64, time_to_live: i64, answer: &Read<V>) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.held.get_mut(key).filter(|entry| entry.id == id) else {
            return;
        };
        match answer {
            Ok(value) if time_to_live > 0 => {
                entry.slot = Slot::Done {
                    value: value.clone(),
                    expires_at: (self.clock)() + time_to_live,
                };
            }
            _ => {
                entries.held.shift_remove(key);
            }
        }
    }

    /// `Cache.getSuccess`: the value a finished lookup left, without waiting for a running one.
    pub fn get_success(&self, key: &str) -> Option<V> {
        let mut entries = lock(&self.entries);
        let now = (self.clock)();
        let entry = entries.held.shift_remove(key)?;
        if !Self::live(&entry, now) {
            return None;
        }
        let value = match &entry.slot {
            Slot::Done { value, .. } => Some(value.clone()),
            Slot::Pending(_) => None,
        };
        entries.held.insert(key.to_owned(), entry);
        value
    }

    /// `Cache.set`.
    pub fn set(&self, key: &str, value: V, time_to_live: i64) {
        let mut entries = lock(&self.entries);
        if time_to_live <= 0 {
            entries.held.shift_remove(key);
            return;
        }
        entries.next_id += 1;
        let entry = Entry {
            id: entries.next_id,
            slot: Slot::Done {
                value,
                expires_at: (self.clock)() + time_to_live,
            },
        };
        entries.held.insert(key.to_owned(), entry);
        self.trim(&mut entries);
    }

    /// `Cache.has`.
    pub fn has(&self, key: &str) -> bool {
        let entries = lock(&self.entries);
        let now = (self.clock)();
        entries
            .held
            .get(key)
            .is_some_and(|entry| Self::live(entry, now))
    }

    /// `Cache.entries`: the values held, least recently read first; expired entries leave.
    pub fn entries(&self) -> Vec<(String, V)> {
        let mut entries = lock(&self.entries);
        let now = (self.clock)();
        entries.held.retain(|_, entry| Self::live(entry, now));
        entries
            .held
            .iter()
            .filter_map(|(key, entry)| match &entry.slot {
                Slot::Done { value, .. } => Some((key.clone(), value.clone())),
                Slot::Pending(_) => None,
            })
            .collect()
    }

    /// The size of `Cache.keys`; expired entries leave.
    pub fn len(&self) -> usize {
        let mut entries = lock(&self.entries);
        let now = (self.clock)();
        entries.held.retain(|_, entry| Self::live(entry, now));
        entries.held.len()
    }

    /// `Cache.invalidate`.
    pub fn invalidate(&self, key: &str) {
        lock(&self.entries).held.shift_remove(key);
    }

    /// `Cache.invalidateAll`.
    pub fn invalidate_all(&self) {
        lock(&self.entries).held.clear();
    }
}
