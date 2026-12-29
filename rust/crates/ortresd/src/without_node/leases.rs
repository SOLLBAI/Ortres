//! `OrtresdWriteLeases.ts` over whatever a lease here holds: a runtime in place, or updates off.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

pub const LEASE_TTL: Duration = Duration::from_secs(20);
/// At most this many give-backs of leases not yet held are remembered.
const CANCELLED_CAPACITY: usize = 1024;

struct Lease {
    renewed_at: Mutex<Instant>,
    given_back: watch::Sender<bool>,
    ended: watch::Sender<bool>,
}

impl Lease {
    fn new() -> Self {
        Self {
            renewed_at: Mutex::new(Instant::now()),
            given_back: watch::Sender::new(false),
            ended: watch::Sender::new(false),
        }
    }

    fn renew(&self) {
        *lock(&self.renewed_at) = Instant::now();
    }

    async fn is_given_back(&self) {
        // The sender lives as long as `self`.
        let _ = self.given_back.subscribe().wait_for(|given| *given).await;
    }

    /// Ends with the give-back, or once nobody renewed the lease for [`LEASE_TTL`].
    async fn is_over(&self) {
        loop {
            let expires_at = *lock(&self.renewed_at) + LEASE_TTL;
            if expires_at <= Instant::now() {
                tracing::warn!("a lease of a provider expired without a renewal");
                return;
            }
            tokio::select! {
                biased;
                () = self.is_given_back() => return,
                () = tokio::time::sleep_until(expires_at) => {}
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Known {
    leases: HashMap<String, Arc<Lease>>,
    cancelled: VecDeque<String>,
}

#[derive(Default)]
pub struct Leases {
    known: Mutex<Known>,
}

/// A lease that is known. Dropped after what it holds.
struct Entry {
    leases: Arc<Leases>,
    id: String,
    lease: Arc<Lease>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        lock(&self.leases.known).leases.remove(&self.id);
        self.lease.ended.send_replace(true);
    }
}

/// The holder of a lease whose caller still waits for it.
struct Awaited(Option<AbortHandle>);

impl Drop for Awaited {
    fn drop(&mut self) {
        if let Some(holder) = &self.0 {
            holder.abort();
        }
    }
}

impl Leases {
    fn enter(self: &Arc<Self>, id: &str) -> Result<Entry, String> {
        let mut known = lock(&self.known);
        if let Some(position) = known.cancelled.iter().position(|other| other == id) {
            known.cancelled.remove(position);
            return Err(given_back(id));
        }
        if known.leases.contains_key(id) {
            return Err(format!("Lease {id} is already taken"));
        }
        let lease = Arc::new(Lease::new());
        known.leases.insert(id.to_owned(), Arc::clone(&lease));
        Ok(Entry {
            leases: Arc::clone(self),
            id: id.to_owned(),
            lease,
        })
    }

    /// Runs `take` for at most `wait`, and keeps the second part of what it gives until the lease
    /// ends; without one there is only an answer. On an error, and when dropped before the answer,
    /// nothing is held.
    pub async fn acquire<Answer, Kept>(
        self: &Arc<Self>,
        id: &str,
        wait: Duration,
        take: impl Future<Output = (Answer, Option<Kept>)> + Send + 'static,
    ) -> Result<Answer, String>
    where
        Answer: Send + 'static,
        Kept: Send + 'static,
    {
        let entry = self.enter(id)?;
        let (answering, answer) = oneshot::channel();
        let holder = tokio::spawn(async move {
            let (answer, kept) = tokio::select! {
                biased;
                () = entry.lease.is_given_back() => return,
                taken = take => taken,
            };
            entry.lease.renew();
            if answering.send(answer).is_ok() && kept.is_some() {
                entry.lease.is_over().await;
            }
            drop(kept);
        });
        let mut awaited = Awaited(Some(holder.abort_handle()));
        match tokio::time::timeout(wait, answer).await {
            Ok(Ok(answer)) => {
                awaited.0 = None;
                Ok(answer)
            }
            Ok(Err(_)) => Err(given_back(id)),
            Err(_) => {
                holder.abort();
                let _ = holder.await;
                Err(format!("Lease {id} timed out"))
            }
        }
    }

    /// Whether the lease is still held, or waited for.
    pub fn renew(&self, id: &str) -> bool {
        let known = lock(&self.known);
        let lease = known.leases.get(id);
        if let Some(lease) = lease {
            lease.renew();
        }
        lease.is_some()
    }

    /// Returns once nothing is held. A lease not yet asked for is cancelled.
    pub async fn release(&self, id: &str) {
        let lease = {
            let mut known = lock(&self.known);
            let lease = known.leases.get(id).cloned();
            if lease.is_none() {
                known.cancelled.push_back(id.to_owned());
                if known.cancelled.len() > CANCELLED_CAPACITY {
                    known.cancelled.pop_front();
                }
            }
            lease
        };
        let Some(lease) = lease else {
            return;
        };
        let mut ended = lease.ended.subscribe();
        lease.given_back.send_replace(true);
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

fn given_back(id: &str) -> String {
    format!("Lease {id} was given back before it was held")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::future::{pending, ready};

    use pretty_assertions::assert_eq;
    use tokio::sync::Semaphore;

    use super::*;

    const WAIT: Duration = Duration::from_secs(30);

    /// Holds the only permit, as a runtime in use is held.
    async fn hold(
        leases: &Arc<Leases>,
        id: &str,
        place: &Arc<Semaphore>,
    ) -> Result<&'static str, String> {
        let place = Arc::clone(place);
        let take = async move { ("held", place.acquire_owned().await.ok()) };
        leases.acquire(id, WAIT, take).await
    }

    #[tokio::test(start_paused = true)]
    async fn holds_until_the_give_back_or_the_last_renewal_is_old() {
        let (leases, place) = (Arc::new(Leases::default()), Arc::new(Semaphore::new(1)));
        assert_eq!(hold(&leases, "a", &place).await, Ok("held"));
        assert_eq!(place.available_permits(), 0);
        assert!(hold(&leases, "a", &place).await.is_err());
        leases.release("a").await;
        assert_eq!(place.available_permits(), 1);
        assert!(!leases.renew("a"));

        assert_eq!(hold(&leases, "b", &place).await, Ok("held"));
        for _ in 0..3 {
            tokio::time::sleep(LEASE_TTL / 2).await;
            assert!(leases.renew("b"));
        }
        // Free as soon as the lease lapses, and not before.
        let since = Instant::now();
        let freed = place.acquire().await.unwrap();
        assert_eq!(since.elapsed().as_secs(), LEASE_TTL.as_secs());
        drop(freed);
        assert!(!leases.renew("b"));
    }

    #[tokio::test(start_paused = true)]
    async fn holds_nothing_without_success() {
        let (leases, place) = (Arc::new(Leases::default()), Arc::new(Semaphore::new(1)));
        leases.release("early").await;
        assert!(hold(&leases, "early", &place).await.is_err());

        let refused = leases.acquire("refused", WAIT, ready(("refused", None::<()>)));
        assert_eq!(refused.await, Ok("refused"));
        let never = leases.acquire("late", WAIT, pending::<((), Option<()>)>());
        assert!(never.await.is_err());

        let taken = place.acquire().await.unwrap();
        let waiting = tokio::time::timeout(Duration::from_secs(1), hold(&leases, "gone", &place));
        assert!(waiting.await.is_err());
        drop(taken);
        tokio::task::yield_now().await;
        assert_eq!(place.available_permits(), 1);
        assert!(!leases.renew("gone"));
        assert!(!leases.renew("late"));
    }
}
