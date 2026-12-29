//! The background fetches of `GitVcsDriverCore.ts` that keep status current: one at a time for each
//! remote, which a pull of the same remote takes over or waits for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use indexmap::IndexMap;
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;

use super::Repositories;
use super::isolated_fetch::isolated_fetch;

/// `STATUS_UPSTREAM_REFRESH_INTERVAL`.
const FRESH_FOR: Duration = Duration::from_secs(15);
/// `STATUS_UPSTREAM_REFRESH_TIMEOUT`: how long a status read waits; the fetch goes on after it.
const WAIT: Duration = Duration::from_secs(5);
const FIRST_COOLDOWN: Duration = Duration::from_secs(30);
const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const CAPACITY: usize = 2048;
const AT_ONCE: usize = 4;

/// The common Git directory and the remote.
type Key = (String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Running,
    Claimed,
    /// The claim is over; whether its pull fetched everything.
    Settled(bool),
}

struct Fetch {
    phase: watch::Sender<Phase>,
    /// Whether it succeeded, once it ended.
    ended: watch::Sender<Option<bool>>,
}

impl Fetch {
    /// `false` when somebody else took the queued fetch first.
    fn take(&self, next: Phase) -> bool {
        self.phase.send_if_modified(|phase| {
            let is_queued = *phase == Phase::Queued;
            if is_queued {
                *phase = next;
            }
            is_queued
        })
    }

    async fn end(&self) -> bool {
        let mut ended = self.ended.subscribe();
        let ended = ended.wait_for(Option::is_some).await;
        ended.is_ok_and(|succeeded| *succeeded == Some(true))
    }
}

struct Failures {
    count: u32,
    retry_at: Instant,
}

#[derive(Default)]
struct State {
    pending: HashMap<Key, Arc<Fetch>>,
    failures: IndexMap<Key, Failures>,
    fresh_until: IndexMap<Key, Instant>,
}

fn cooldown(failures: u32) -> Duration {
    let doubled = 2u32.saturating_pow(failures.saturating_sub(1));
    FIRST_COOLDOWN.saturating_mul(doubled).min(MAX_COOLDOWN)
}

/// Keeps the newest [`CAPACITY`] entries.
fn put<T>(entries: &mut IndexMap<Key, T>, key: Key, value: T) {
    entries.shift_remove(&key);
    entries.insert(key, value);
    if entries.len() > CAPACITY {
        entries.shift_remove_index(0);
    }
}

pub struct StatusFetches {
    repositories: Repositories,
    state: Mutex<State>,
    turns: Semaphore,
}

/// Removes the fetch when its task ends in any way.
struct Pending {
    fetches: Arc<StatusFetches>,
    key: Key,
    fetch: Arc<Fetch>,
    succeeded: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.fetches.state().pending.remove(&self.key);
        self.fetch.ended.send_replace(Some(self.succeeded));
    }
}

/// `claimStatusFetch`. Dropped without [`Self::settle`], the claimed fetch still runs.
pub struct Claim(Option<Arc<Fetch>>);

impl Claim {
    pub fn settle(self, fetched_all: bool) {
        if let Some(fetch) = &self.0 {
            fetch.phase.send_replace(Phase::Settled(fetched_all));
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(fetch) = &self.0 {
            fetch.phase.send_if_modified(|phase| {
                let is_claimed = *phase == Phase::Claimed;
                if is_claimed {
                    *phase = Phase::Settled(false);
                }
                is_claimed
            });
        }
    }
}

impl StatusFetches {
    pub fn new(repositories: Repositories) -> Arc<Self> {
        Arc::new(Self {
            repositories,
            state: Mutex::default(),
            turns: Semaphore::new(AT_ONCE),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes over the remote's queued fetch, or waits for a running one.
    pub async fn claim(&self, common_dir: String, remote: String) -> Claim {
        let pending = self.state().pending.get(&(common_dir, remote)).cloned();
        let Some(fetch) = pending else {
            return Claim(None);
        };
        if fetch.take(Phase::Claimed) {
            return Claim(Some(fetch));
        }
        fetch.end().await;
        Claim(None)
    }

    /// `statusRemoteRefreshCache`: fetches unless that was just done, and waits for it a while. A
    /// failure only leaves the refs as they are.
    pub async fn refresh(self: &Arc<Self>, common_dir: String, remote: String) {
        let key = (common_dir, remote);
        let now = Instant::now();
        let is_fresh = |state: &State| {
            state
                .fresh_until
                .get(&key)
                .is_some_and(|until| now < *until)
        };
        if is_fresh(&self.state()) {
            return;
        }
        let succeeded = self.fetch(&key).await;
        let mut state = self.state();
        let lasts = if succeeded {
            FRESH_FOR
        } else {
            cooldown(
                state
                    .failures
                    .get(&key)
                    .map_or(1, |failures| failures.count),
            )
        };
        put(&mut state.fresh_until, key, Instant::now() + lasts);
    }

    /// `fetchRemoteForStatus`: `false` when the fetch failed while this waited.
    async fn fetch(self: &Arc<Self>, key: &Key) -> bool {
        let fetch = {
            let mut state = self.state();
            let failures = state.failures.get(key);
            if failures.is_some_and(|failures| Instant::now() < failures.retry_at) {
                return true;
            }
            match state.pending.get(key) {
                Some(fetch) => Arc::clone(fetch),
                None => {
                    let fetch = Arc::new(Fetch {
                        phase: watch::Sender::new(Phase::Queued),
                        ended: watch::Sender::new(None),
                    });
                    state.pending.insert(key.clone(), Arc::clone(&fetch));
                    // A task of its own: a status read that stops waiting must not end the fetch.
                    tokio::spawn(run(Pending {
                        fetches: Arc::clone(self),
                        key: key.clone(),
                        fetch: Arc::clone(&fetch),
                        succeeded: false,
                    }));
                    fetch
                }
            }
        };
        (tokio::time::timeout(WAIT, fetch.end()).await).unwrap_or(true)
    }

    async fn fetch_now(&self, key: &Key) -> bool {
        let fetched = match self.repositories.git() {
            Ok(git) => isolated_fetch(&git, &key.0, &key.1).await,
            Err(error) => Err(error),
        };
        let mut state = self.state();
        let Err(error) = fetched else {
            state.failures.shift_remove(key);
            return true;
        };
        let count = state.failures.get(key).map_or(0, |failures| failures.count) + 1;
        let retry_at = Instant::now() + cooldown(count);
        put(
            &mut state.failures,
            key.clone(),
            Failures { count, retry_at },
        );
        drop(state);
        tracing::warn!(error, "a background Git fetch failed");
        false
    }
}

async fn run(mut pending: Pending) {
    let fetches = Arc::clone(&pending.fetches);
    let mut phase = pending.fetch.phase.subscribe();
    let claimed = async {
        let _ = phase.wait_for(|phase| *phase != Phase::Queued).await;
    };
    let turn = tokio::select! {
        biased;
        () = claimed => None,
        turn = fetches.turns.acquire() => turn.ok(),
    };
    if turn.is_some() && pending.fetch.take(Phase::Running) {
        pending.succeeded = fetches.fetch_now(&pending.key).await;
        return;
    }
    drop(turn);
    let settled = phase.wait_for(|phase| matches!(phase, Phase::Settled(_)));
    let is_fetched = (settled.await).is_ok_and(|phase| *phase == Phase::Settled(true));
    if is_fetched {
        pending.succeeded = true;
        return;
    }
    let _turn = fetches.turns.acquire().await;
    pending.succeeded = fetches.fetch_now(&pending.key).await;
}

#[cfg(test)]
#[allow(clippy::expect_used)]
impl StatusFetches {
    /// Keeps every fetch queued until the answer is dropped.
    pub async fn hold_turns(&self) -> tokio::sync::SemaphorePermit<'_> {
        let turns = u32::try_from(AT_ONCE).unwrap_or(u32::MAX);
        self.turns.acquire_many(turns).await.expect("the turns")
    }

    /// Whether a fetch of the remote is queued, runs or is claimed.
    pub fn is_pending(&self, common_dir: &str, remote: &str) -> bool {
        let key = (common_dir.to_owned(), remote.to_owned());
        self.state().pending.contains_key(&key)
    }

    /// Forgets that a fetch was just done.
    pub fn expire(&self) {
        self.state().fresh_until.clear();
    }
}
