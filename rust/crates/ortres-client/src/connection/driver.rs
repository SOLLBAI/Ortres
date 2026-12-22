//! `supervisor.ts`'s `run` and `runAttempt` for one direct route, around the pure reducer.

use super::handle::Shared;
use super::monitor::Monitor;
use super::session::{Session, prepare};
use super::{lock, now_ms};
use crate::supervisor::reducer::{
    AfterAttempt, AttemptOutcome, AttemptPlan, BACKOFF_RESET_AFTER_MS, ConnectionAttemptError,
    ConnectionAttemptStage, EstablishmentWatch, LoopStep, NetworkStatus, RetryLoop,
    SupervisorSignal, connected_state, connecting_state, establishment_budget_ms, idle_wait_ends,
    retry_wait_ends,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

pub(super) type Signals = mpsc::UnboundedReceiver<SupervisorSignal>;

/// `Shared` holds the sender, so the queue only closes together with this task.
pub(super) async fn next_signal(signals: &mut Signals) -> SupervisorSignal {
    match signals.recv().await {
        Some(signal) => signal,
        None => std::future::pending().await,
    }
}

async fn wait_for(signals: &mut Signals, ends: fn(&SupervisorSignal) -> Option<bool>) -> bool {
    loop {
        if let Some(activated) = ends(&next_signal(signals).await) {
            return activated;
        }
    }
}

/// `Random.next`: uniform in `[0, 1)`.
fn random() -> f64 {
    let mut bytes = [0u8; 8];
    match getrandom::fill(&mut bytes) {
        Ok(()) => (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64,
        Err(_) => 0.5,
    }
}

pub(super) struct Supervisor {
    shared: Arc<Shared>,
    signals: Signals,
    ladder: RetryLoop,
    probe_unanswered: bool,
}

impl Supervisor {
    pub fn new(shared: Arc<Shared>, signals: Signals) -> Self {
        Self {
            shared,
            signals,
            ladder: RetryLoop::new(),
            probe_unanswered: false,
        }
    }

    pub async fn run(mut self) {
        loop {
            let retry = self.shared.retry_requested.swap(false, Ordering::AcqRel);
            match self.ladder.begin(self.shared.intent(), retry) {
                LoopStep::Idle(state) => {
                    self.shared.publish(state);
                    wait_for(&mut self.signals, idle_wait_ends).await;
                }
                LoopStep::Offline(state) => {
                    self.shared.publish(state);
                    let activated = wait_for(&mut self.signals, idle_wait_ends).await;
                    self.ladder.wait_ended(activated);
                }
                LoopStep::Attempt(plan) => self.attempt(&plan).await,
            }
        }
    }

    async fn attempt(&mut self, plan: &AttemptPlan) {
        let outcome = self.run_attempt(plan).await;
        self.shared.set_session(None);
        let failed_probe = std::mem::take(&mut self.probe_unanswered);
        let intent = self.shared.intent();
        match self
            .ladder
            .finish(plan, outcome, failed_probe, intent, now_ms(), random)
        {
            AfterAttempt::Continue => {}
            AfterAttempt::Reconnect(state) => self.shared.publish(state),
            AfterAttempt::Blocked(state) => {
                self.shared.publish(state);
                let activated = wait_for(&mut self.signals, idle_wait_ends).await;
                self.ladder.wait_ended(activated);
            }
            AfterAttempt::Backoff { state, delay_ms } => {
                self.shared.publish(state);
                let activated = tokio::select! {
                    activated = wait_for(&mut self.signals, retry_wait_ends) => activated,
                    () = tokio::time::sleep(Duration::from_millis(delay_ms)) => false,
                };
                self.ladder.wait_ended(activated);
            }
        }
    }

    async fn run_attempt(&mut self, plan: &AttemptPlan) -> AttemptOutcome {
        let interrupted = |reset_retry| AttemptOutcome::Interrupted {
            established: false,
            stable: false,
            reset_retry,
        };
        let shared = Arc::clone(&self.shared);
        let mut watch = EstablishmentWatch {
            target: shared.endpoint.target(),
            uses_relay: false,
            ignore_offline: plan.ignore_offline,
            device_offline: shared.device_offline.load(Ordering::Acquire),
        };
        let synchronizing = AtomicBool::new(false);
        let started = Instant::now();
        let established = {
            let establish = establish(&shared, plan, &synchronizing);
            tokio::pin!(establish);
            loop {
                let budget =
                    establishment_budget_ms(1, u32::from(synchronizing.load(Ordering::Relaxed)));
                let deadline = started + Duration::from_millis(budget);
                tokio::select! {
                    result = &mut establish => break result,
                    signal = next_signal(&mut self.signals) => {
                        let retry_flag = shared.retry_requested.load(Ordering::Acquire);
                        if let Some(interrupt) = watch.read(&signal, retry_flag) {
                            return interrupted(interrupt.reset_retry);
                        }
                    }
                    () = tokio::time::sleep_until(deadline) => {
                        let synchronized = u32::from(synchronizing.load(Ordering::Relaxed));
                        if budget >= establishment_budget_ms(1, synchronized) {
                            break Err(ConnectionAttemptError::setup_timeout(&lock(&shared.label)));
                        }
                    }
                }
            }
        };
        let session = match established {
            Ok(session) => Arc::new(session),
            Err(error) => {
                return AttemptOutcome::Failure {
                    established: false,
                    stable: false,
                    error,
                };
            }
        };
        let intent = shared.intent();
        if !intent.desired || (intent.network == NetworkStatus::Offline && !plan.ignore_offline) {
            return interrupted(false);
        }

        let connected_at = Instant::now();
        *lock(&shared.environment_id) = Some(session.environment_id().to_owned());
        self.ladder.connected(plan);
        shared.set_session(Some(Arc::clone(&session)));
        shared.publish(connected_state(
            intent,
            plan.next_generation,
            plan.attempt,
            Vec::new(),
        ));
        let monitor = Monitor {
            session: &session,
            route: shared.endpoint.route,
            retry_requested: &shared.retry_requested,
            probe_unanswered: &mut self.probe_unanswered,
        };
        let ended = tokio::select! {
            error = session.closed() => Err(error),
            ended = monitor.run(&mut self.signals) => ended,
        };
        let stable = connected_at.elapsed() >= Duration::from_millis(BACKOFF_RESET_AFTER_MS);
        match ended {
            Ok(reset_retry) => AttemptOutcome::Interrupted {
                established: true,
                stable,
                reset_retry,
            },
            Err(error) => AttemptOutcome::Failure {
                established: true,
                stable,
                error,
            },
        }
    }
}

/// `ConnectionDriver.connect`: authorize, open the socket, wait for the configuration.
async fn establish(
    shared: &Shared,
    plan: &AttemptPlan,
    synchronizing: &AtomicBool,
) -> Result<Session, ConnectionAttemptError> {
    let report = |stage| {
        shared.publish(connecting_state(
            shared.intent(),
            plan.next_generation,
            plan.attempt,
            plan.last_failure.clone(),
            stage,
        ));
    };
    report(ConnectionAttemptStage::Preparing);
    let expected = lock(&shared.environment_id).clone();
    let prepared = prepare(shared.http(), expected.as_deref()).await?;
    lock(&shared.label).clone_from(&prepared.label);
    report(ConnectionAttemptStage::Opening);
    let session = Session::open(
        prepared,
        Arc::clone(&shared.clocks),
        Arc::clone(&shared.on_change),
    )
    .await?;
    synchronizing.store(true, Ordering::Relaxed);
    report(ConnectionAttemptStage::Synchronizing);
    session.ready().await?;
    Ok(session)
}
