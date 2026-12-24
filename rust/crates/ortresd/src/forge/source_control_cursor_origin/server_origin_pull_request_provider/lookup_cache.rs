//! The part of `effect/Cache` the Cursor Origin provider uses: one lookup per key at a time, whose
//! answer is kept for as long as it says, dropping the least recently used beyond a capacity.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

type Lookup<V> = Shared<BoxFuture<'static, V>>;

enum State<V: Clone> {
    /// Weak, so a lookup every caller gave up on is started again rather than resumed.
    Pending(WeakShared<BoxFuture<'static, V>>),
    Done {
        value: V,
        expires_at: i64,
    },
}

struct Entry<V: Clone> {
    key: String,
    id: u64,
    state: State<V>,
}

struct Entries<V: Clone> {
    /// Least recently used first.
    list: Vec<Entry<V>>,
    next_id: u64,
}

pub struct LookupCache<V: Clone> {
    entries: Arc<Mutex<Entries<V>>>,
    capacity: usize,
    /// How long an answer is kept, in milliseconds; not at all for `0`.
    time_to_live: fn(&V) -> i64,
    now: Clock,
}

fn lock<V: Clone>(entries: &Mutex<Entries<V>>) -> MutexGuard<'_, Entries<V>> {
    entries.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<V: Clone + Send + Sync + 'static> LookupCache<V> {
    pub fn new(capacity: usize, now: Clock, time_to_live: fn(&V) -> i64) -> Self {
        Self {
            entries: Arc::new(Mutex::new(Entries {
                list: Vec::new(),
                next_id: 0,
            })),
            capacity,
            time_to_live,
            now,
        }
    }

    pub async fn get(&self, key: String, lookup: impl FnOnce() -> BoxFuture<'static, V>) -> V {
        self.lookup(key, lookup).await
    }

    fn lookup(&self, key: String, lookup: impl FnOnce() -> BoxFuture<'static, V>) -> Lookup<V> {
        let mut entries = lock(&self.entries);
        if let Some(at) = entries.list.iter().position(|entry| entry.key == key) {
            let entry = entries.list.remove(at);
            let held = match &entry.state {
                State::Pending(pending) => pending.upgrade(),
                State::Done { value, expires_at } if *expires_at > (self.now)() => {
                    Some(std::future::ready(value.clone()).boxed().shared())
                }
                State::Done { .. } => None,
            };
            if let Some(held) = held {
                entries.list.push(entry);
                return held;
            }
        }
        let id = entries.next_id;
        entries.next_id += 1;
        let read = lookup();
        let kept = self.entries.clone();
        let (time_to_live, now) = (self.time_to_live, self.now.clone());
        let pending = async move {
            let value = read.await;
            let ttl = time_to_live(&value);
            let mut entries = lock(&kept);
            // Gone when the key was invalidated or evicted meanwhile.
            if let Some(at) = entries.list.iter().position(|entry| entry.id == id) {
                let mut entry = entries.list.remove(at);
                if ttl > 0 {
                    entry.state = State::Done {
                        value: value.clone(),
                        expires_at: now() + ttl,
                    };
                    entries.list.insert(at, entry);
                }
            }
            value
        }
        .boxed()
        .shared();
        if let Some(weak) = pending.downgrade() {
            entries.list.push(Entry {
                key,
                id,
                state: State::Pending(weak),
            });
            if entries.list.len() > self.capacity {
                entries.list.remove(0);
            }
        }
        pending
    }

    pub fn invalidate(&self, key: &str) {
        lock(&self.entries).list.retain(|entry| entry.key != key);
    }

    /// Drops every key `matches` names.
    pub fn invalidate_where(&self, matches: impl Fn(&str) -> bool) {
        lock(&self.entries)
            .list
            .retain(|entry| !matches(&entry.key));
    }

    pub fn invalidate_all(&self) {
        lock(&self.entries).list.clear();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use futures::channel::oneshot;

    use super::*;

    fn cache(capacity: usize) -> (LookupCache<i64>, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(0));
        let now = clock.clone();
        let cache = LookupCache::new(
            capacity,
            Arc::new(move || now.load(Ordering::SeqCst)),
            // A negative answer is not kept.
            |value| if *value < 0 { 0 } else { 10 },
        );
        (cache, clock)
    }

    fn answer(value: i64) -> impl FnOnce() -> BoxFuture<'static, i64> {
        move || std::future::ready(value).boxed()
    }

    fn unasked() -> BoxFuture<'static, i64> {
        panic!("the answer was held")
    }

    #[tokio::test]
    async fn keeps_an_answer_until_it_expires() {
        let (cache, clock) = cache(2);
        assert_eq!(cache.get("a".into(), answer(1)).await, 1);
        clock.store(9, Ordering::SeqCst);
        assert_eq!(cache.get("a".into(), unasked).await, 1);
        clock.store(10, Ordering::SeqCst);
        assert_eq!(cache.get("a".into(), answer(-2)).await, -2);
        assert_eq!(cache.get("a".into(), answer(3)).await, 3);
        cache.invalidate("a");
        assert_eq!(cache.get("a".into(), answer(4)).await, 4);
    }

    #[tokio::test]
    async fn drops_the_least_recently_used() {
        let (cache, _) = cache(2);
        cache.get("a".into(), answer(1)).await;
        cache.get("b".into(), answer(2)).await;
        cache.get("a".into(), unasked).await;
        cache.get("c".into(), answer(3)).await;
        assert_eq!(cache.get("a".into(), unasked).await, 1);
        assert_eq!(cache.get("b".into(), answer(5)).await, 5);
    }

    #[tokio::test]
    async fn shares_a_running_lookup_and_forgets_an_invalidated_one() {
        let (cache, _) = cache(2);
        let (send, receive) = oneshot::channel();
        let first = cache.lookup("a".into(), || receive.map(Result::unwrap).boxed());
        let second = cache.lookup("a".into(), unasked);
        cache.invalidate("a");
        send.send(1).unwrap();
        assert_eq!(futures::join!(first, second), (1, 1));
        assert_eq!(cache.get("a".into(), answer(2)).await, 2);
    }

    #[tokio::test]
    async fn starts_an_abandoned_lookup_again() {
        let (cache, _) = cache(2);
        drop(cache.lookup("a".into(), || std::future::pending().boxed()));
        assert_eq!(cache.get("a".into(), answer(1)).await, 1);
    }
}
