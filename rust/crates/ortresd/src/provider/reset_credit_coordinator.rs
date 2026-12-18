#![allow(dead_code)]
//! Port of `apps/server/src/provider/resetCreditCoordinator.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::sleep;
use uuid::Uuid;

/// `ProviderConsumeResetCreditOutcome` from `@ortres/contracts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderConsumeResetCreditOutcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

impl ProviderConsumeResetCreditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderConsumeResetCreditOutcome::Reset => "reset",
            ProviderConsumeResetCreditOutcome::NothingToReset => "nothingToReset",
            ProviderConsumeResetCreditOutcome::NoCredit => "noCredit",
            ProviderConsumeResetCreditOutcome::AlreadyRedeemed => "alreadyRedeemed",
        }
    }
}

/// `ServerProviderUsageLimits.unavailable.reason` from `@ortres/contracts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerProviderUsageUnavailableReason {
    Unsupported,
    ProbeFailed,
}

impl ServerProviderUsageUnavailableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ServerProviderUsageUnavailableReason::Unsupported => "unsupported",
            ServerProviderUsageUnavailableReason::ProbeFailed => "probeFailed",
        }
    }
}

/// The inline `unavailable` object of `ServerProviderUsageLimits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProviderUsageUnavailable {
    pub reason: ServerProviderUsageUnavailableReason,
    pub message: Option<String>,
}

/// The fields of `ServerProviderUsageLimits` the coordinator reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProviderUsageLimits {
    pub checked_at: String,
    pub unavailable: Option<ServerProviderUsageUnavailable>,
}

/// `Pick<ServerProvider, "usageLimits">`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSnapshot {
    pub usage_limits: Option<ServerProviderUsageLimits>,
}

/// TS `interface AccountRedemptionState`. Effect's `Semaphore(1)` and `Ref` become `Mutex`es.
pub struct AccountRedemptionState {
    pub lock: Mutex<()>,
    pub pending_key: Mutex<Option<String>>,
}

/// TS `ResetCreditCoordinator`. Instances sharing a login directory share credits; redemptions
/// are serialized on that directory.
pub struct ResetCreditCoordinator {
    states: Mutex<HashMap<String, Arc<AccountRedemptionState>>>,
    generator: Mutex<Box<dyn FnMut() -> String + Send>>,
}

fn with_generator(generator: Box<dyn FnMut() -> String + Send>) -> ResetCreditCoordinator {
    ResetCreditCoordinator {
        states: Mutex::new(HashMap::new()),
        generator: Mutex::new(generator),
    }
}

/// A v4 UUID text, as `SecureRandom.uuidV4()` returns.
fn uuid_v4() -> String {
    Uuid::new_v4().to_string()
}

/// `make`: a coordinator whose idempotency keys come from a random UUID generator.
pub fn make() -> ResetCreditCoordinator {
    with_generator(Box::new(uuid_v4))
}

/// `layer`: the service construction, without Effect's Layer wrapper.
pub fn layer() -> ResetCreditCoordinator {
    make()
}

/// `layerTest`: deterministic keys from the same counter-filled bytes `layerTest` feeds
/// `SecureRandom.make`.
pub fn layer_test() -> ResetCreditCoordinator {
    let mut counter: u32 = 0;
    with_generator(Box::new(move || {
        counter = counter.wrapping_add(1);
        let filled = (counter & 0xff) as u8;
        let mut bytes = [filled; 16];
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes).to_string()
    }))
}

impl ResetCreditCoordinator {
    // Create account locks atomically so concurrent first redemptions cannot use separate locks.
    async fn state_for(&self, account_key: &str) -> Arc<AccountRedemptionState> {
        let mut states = self.states.lock().await;
        states
            .entry(account_key.to_string())
            .or_insert_with(|| {
                Arc::new(AccountRedemptionState {
                    lock: Mutex::new(()),
                    pending_key: Mutex::new(None),
                })
            })
            .clone()
    }

    async fn next_key(&self) -> String {
        let mut generator = self.generator.lock().await;
        generator()
    }

    /// `redeem`. Reuses the idempotency key until an outcome or settled failure; timeouts keep
    /// it for retry. The error is the caller's `consume` error.
    pub async fn redeem<E, Fut>(
        &self,
        account_key: &str,
        consume: impl FnOnce(String) -> Fut,
        is_settled: Option<&(dyn Fn(&E) -> bool + Sync)>,
    ) -> Result<ProviderConsumeResetCreditOutcome, E>
    where
        Fut: Future<Output = Result<ProviderConsumeResetCreditOutcome, E>>,
    {
        let state = self.state_for(account_key).await;
        let _permit = state.lock.lock().await;
        let existing = state.pending_key.lock().await.clone();
        let idempotency_key = match existing {
            Some(key) => key,
            None => self.next_key().await,
        };
        *state.pending_key.lock().await = Some(idempotency_key.clone());
        match consume(idempotency_key).await {
            Ok(outcome) => {
                *state.pending_key.lock().await = None;
                Ok(outcome)
            }
            Err(error) => {
                if is_settled.is_some_and(|settled| settled(&error)) {
                    *state.pending_key.lock().await = None;
                }
                Err(error)
            }
        }
    }
}

/// Re-probe after a redemption; true once a `reset` shows fresh limits. A failed usage read
/// republishes the pre-redemption windows, which are known stale after a reset, so retry
/// briefly instead of leaving them until the periodic check.
///
/// `outcome`, `getSnapshot` and `refresh` are the fields of `refreshAfterRedemption`'s input;
/// `refresh` is called at once, then repeated up to 3 more times (4 probes) with exponential
/// delays of 1, 2 and 4 seconds.
pub async fn refresh_after_redemption<Fut>(
    outcome: ProviderConsumeResetCreditOutcome,
    get_snapshot: UsageSnapshot,
    mut refresh: impl FnMut() -> Fut,
) -> bool
where
    Fut: Future<Output = UsageSnapshot>,
{
    let before = get_snapshot
        .usage_limits
        .as_ref()
        .map(|limits| limits.checked_at.clone());
    let mut probes = 0usize;
    loop {
        let snapshot = refresh().await;
        probes += 1;
        let confirmed = outcome != ProviderConsumeResetCreditOutcome::Reset
            || snapshot.usage_limits.as_ref().is_some_and(|limits| {
                before.as_deref() != Some(limits.checked_at.as_str())
                    && limits.unavailable.as_ref().is_none_or(|unavailable| {
                        unavailable.reason != ServerProviderUsageUnavailableReason::ProbeFailed
                    })
            });
        if confirmed || probes >= 4 {
            return confirmed;
        }
        sleep(Duration::from_secs(1 << (probes - 1))).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;
    use tokio::sync::Semaphore;

    use super::{
        ProviderConsumeResetCreditOutcome, ServerProviderUsageLimits, UsageSnapshot, layer_test,
        refresh_after_redemption,
    };

    #[tokio::test]
    async fn re_sends_the_same_idempotency_key_after_a_failed_attempt_then_clears_it() {
        let coordinator = layer_test();
        let keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::new(AtomicUsize::new(0));
        let consume = |keys: Arc<Mutex<Vec<String>>>, attempts: Arc<AtomicUsize>| {
            move |key: String| {
                let keys = keys.clone();
                let attempts = attempts.clone();
                async move {
                    keys.lock().unwrap().push(key);
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    if attempt == 1 {
                        Err("timed out")
                    } else {
                        Ok(ProviderConsumeResetCreditOutcome::Reset)
                    }
                }
            }
        };

        let first = coordinator
            .redeem("acct", consume(keys.clone(), attempts.clone()), None)
            .await;
        assert!(first.is_err());
        let second = coordinator
            .redeem("acct", consume(keys.clone(), attempts.clone()), None)
            .await;
        assert_eq!(second, Ok(ProviderConsumeResetCreditOutcome::Reset));
        let third = coordinator
            .redeem("acct", consume(keys.clone(), attempts.clone()), None)
            .await;
        assert_eq!(third, Ok(ProviderConsumeResetCreditOutcome::Reset));

        let seen = keys.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0], seen[1]);
        assert_ne!(seen[1], seen[2]);
    }

    #[tokio::test]
    async fn starts_a_fresh_attempt_after_a_settled_failure() {
        let coordinator = layer_test();
        let keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let consume = |keys: Arc<Mutex<Vec<String>>>| {
            move |key: String| {
                let keys = keys.clone();
                async move {
                    keys.lock().unwrap().push(key);
                    Err("cooldown")
                }
            }
        };
        let is_settled = |error: &&'static str| *error == "cooldown";

        let first = coordinator
            .redeem("acct", consume(keys.clone()), Some(&is_settled))
            .await;
        assert_eq!(first, Err("cooldown"));
        let second = coordinator
            .redeem("acct", consume(keys.clone()), Some(&is_settled))
            .await;
        assert_eq!(second, Err("cooldown"));

        let seen = keys.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert_ne!(seen[0], seen[1]);
    }

    #[tokio::test]
    async fn serialises_concurrent_redemptions_on_the_same_account_not_per_caller() {
        let coordinator = Arc::new(layer_test());
        let gate = Arc::new(Semaphore::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawn_redeem = |account: &'static str| {
            let coordinator = coordinator.clone();
            let gate = gate.clone();
            let in_flight = in_flight.clone();
            let peak = peak.clone();
            tokio::spawn(async move {
                coordinator
                    .redeem(
                        account,
                        |_key| {
                            let gate = gate.clone();
                            let in_flight = in_flight.clone();
                            let peak = peak.clone();
                            async move {
                                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                                peak.fetch_max(now, Ordering::SeqCst);
                                let Ok(_permit) = gate.acquire().await else {
                                    return Err("closed");
                                };
                                in_flight.fetch_sub(1, Ordering::SeqCst);
                                Ok(ProviderConsumeResetCreditOutcome::Reset)
                            }
                        },
                        None,
                    )
                    .await
            })
        };

        let a = spawn_redeem("acct");
        let b = spawn_redeem("acct");
        tokio::task::yield_now().await;
        gate.add_permits(2);
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn keeps_different_accounts_independent() {
        let coordinator = Arc::new(layer_test());
        let gate = Arc::new(Semaphore::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let spawn_redeem = |account: &'static str| {
            let coordinator = coordinator.clone();
            let gate = gate.clone();
            let in_flight = in_flight.clone();
            let peak = peak.clone();
            tokio::spawn(async move {
                coordinator
                    .redeem(
                        account,
                        |_key| {
                            let gate = gate.clone();
                            let in_flight = in_flight.clone();
                            let peak = peak.clone();
                            async move {
                                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                                peak.fetch_max(now, Ordering::SeqCst);
                                let Ok(_permit) = gate.acquire().await else {
                                    return Err("closed");
                                };
                                Ok(ProviderConsumeResetCreditOutcome::Reset)
                            }
                        },
                        None,
                    )
                    .await
            })
        };

        let a = spawn_redeem("acct-a");
        let b = spawn_redeem("acct-b");
        tokio::task::yield_now().await;
        gate.add_permits(2);
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    fn snapshot(checked_at: &str) -> UsageSnapshot {
        UsageSnapshot {
            usage_limits: Some(ServerProviderUsageLimits {
                checked_at: checked_at.to_string(),
                unavailable: None,
            }),
        }
    }

    async fn probe_until_fresh(fresh_from: usize) -> (bool, usize) {
        let stale = snapshot("t0");
        let probes = Arc::new(AtomicUsize::new(0));
        let confirmed =
            refresh_after_redemption(ProviderConsumeResetCreditOutcome::Reset, stale, {
                let probes = probes.clone();
                move || {
                    let probes = probes.clone();
                    async move {
                        let probe = probes.fetch_add(1, Ordering::SeqCst) + 1;
                        if probe >= fresh_from {
                            snapshot(&format!("t{probe}"))
                        } else {
                            snapshot("t0")
                        }
                    }
                }
            })
            .await;
        (confirmed, probes.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn re_probes_after_a_reset_until_the_limits_are_fresh_then_gives_up() {
        assert_eq!(probe_until_fresh(3).await, (true, 3));
        assert_eq!(probe_until_fresh(usize::MAX).await, (false, 4));
    }
}
