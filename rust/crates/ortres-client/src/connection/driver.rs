//! `supervisor.ts`'s `run` and `runAttempt` for one direct route, around the pure reducer.

use super::handle::Shared;
use super::monitor::Monitor;
use super::session::{Session, prepare};
use super::{lock, now_ms};
use crate::supervisor::reducer::{
    AfterAttempt, AttemptOutcome, AttemptPlan, BACKOFF_RESET_AFTER_MS,
    BETTER_ROUTE_CHECK_INTERVAL_MS, ConnectionAttemptError, ConnectionAttemptStage,
    ConnectionBlockedReason, EstablishmentWatch, LoopStep, NetworkStatus, RetryLoop,
    SupervisorSignal, connected_state, connecting_state, establishment_budget_ms, idle_wait_ends,
    retry_wait_ends, route_checkable, route_cooldown_until_ns,
};
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// `ROUTE_CHECK_HEAD_START_MS`: the direct routes' host checks share this head start.
const ROUTE_CHECK_HEAD_START_MS: u64 = 500;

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
    /// The better route whose answer ended the last session.
    switching_to: Option<usize>,
    /// Better routes that answered their check and then could not be used.
    cooldowns: Vec<Option<u128>>,
    started: Instant,
}

impl Supervisor {
    pub fn new(shared: Arc<Shared>, signals: Signals) -> Self {
        Self {
            shared,
            signals,
            ladder: RetryLoop::new(),
            probe_unanswered: false,
            switching_to: None,
            cooldowns: Vec::new(),
            started: Instant::now(),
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
            target: shared.endpoint().target(),
            uses_relay: false,
            ignore_offline: plan.ignore_offline,
            device_offline: shared.device_offline.load(Ordering::Acquire),
        };
        let routes = shared.route_count();
        let synchronizing = AtomicBool::new(false);
        let started = Instant::now();
        let established = {
            let establish = establish(&shared, plan, &synchronizing);
            tokio::pin!(establish);
            loop {
                let budget = establishment_budget_ms(
                    routes,
                    u32::from(synchronizing.load(Ordering::Relaxed)),
                );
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
                        if budget >= establishment_budget_ms(routes, synchronized) {
                            break Err(ConnectionAttemptError::setup_timeout(&lock(&shared.label)));
                        }
                    }
                }
            }
        };
        let (session, refused) = match established {
            Ok((session, refused)) => (Arc::new(session), refused),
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
            refused,
        ));
        let active = shared.active_route();
        if let Some(wanted) = self.switching_to.take()
            && wanted != active
        {
            self.cooldowns.resize(routes, None);
            let now = self.started.elapsed().as_nanos();
            self.cooldowns[wanted] = Some(route_cooldown_until_ns(now));
        }
        let better = better_route(&shared, active, &self.cooldowns, self.started);
        let monitor = Monitor {
            session: &session,
            route: shared.endpoint().route,
            retry_requested: &shared.retry_requested,
            probe_unanswered: &mut self.probe_unanswered,
        };
        let ended = tokio::select! {
            error = session.closed() => Err(error),
            ended = monitor.run(&mut self.signals) => ended,
            index = better => {
                self.switching_to = Some(index);
                Ok(true)
            }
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

/// Resolves once a route before the one in use answers as this environment and authorizes.
async fn better_route(
    shared: &Shared,
    active: usize,
    cooldowns: &[Option<u128>],
    started: Instant,
) -> usize {
    if active == 0 {
        return std::future::pending().await;
    }
    let expected = lock(&shared.environment_id).clone();
    loop {
        tokio::time::sleep(Duration::from_millis(BETTER_ROUTE_CHECK_INTERVAL_MS)).await;
        for index in 0..active {
            let cooldown = cooldowns.get(index).copied().flatten();
            if route_checkable(cooldown, None, started.elapsed().as_nanos())
                && prepare(shared.route_http(index), expected.as_deref())
                    .await
                    .is_ok()
            {
                return index;
            }
        }
    }
}

struct RouteAttempts<'a, Report> {
    shared: &'a Shared,
    expected: Option<&'a str>,
    synchronizing: &'a AtomicBool,
    report: &'a Report,
    transient: Option<ConnectionAttemptError>,
    blocked: Option<ConnectionAttemptError>,
    refused: Vec<String>,
}

impl<'a, Report: Fn(ConnectionAttemptStage)> RouteAttempts<'a, Report> {
    async fn attempt(&mut self, index: usize) -> Result<Option<Session>, ConnectionAttemptError> {
        let (shared, expected, synchronizing, report) =
            (self.shared, self.expected, self.synchronizing, self.report);
        shared.use_route(index);
        let connecting = connect_route(shared, index, expected, synchronizing, report);
        let result = if shared.route_count() < 2 {
            connecting.await
        } else {
            let budget = Duration::from_millis(establishment_budget_ms(1, 1));
            tokio::time::timeout(budget, connecting)
                .await
                .unwrap_or_else(|_| {
                    Err(ConnectionAttemptError::setup_timeout(&lock(&shared.label)))
                })
        };
        match result {
            Ok(session) => Ok(Some(session)),
            Err(error) => {
                if matches!(
                    error,
                    ConnectionAttemptError::Blocked {
                        reason: ConnectionBlockedReason::Authentication,
                        ..
                    }
                ) {
                    self.refused.push(shared.route_address(index).to_owned());
                }
                // An incompatible server is the same server on every route.
                if matches!(
                    error,
                    ConnectionAttemptError::Blocked {
                        reason: ConnectionBlockedReason::Unsupported,
                        ..
                    }
                ) {
                    return Err(error);
                }
                if matches!(error, ConnectionAttemptError::Transient { .. }) {
                    self.transient.get_or_insert(error);
                } else {
                    self.blocked.get_or_insert(error);
                }
                Ok(None)
            }
        }
    }

    /// Try routes in preference order as their host checks answer. The checks share a head
    /// start, so one silent address does not hold back the rest; late answers take their turn
    /// before the routes that never answered.
    async fn connect(&mut self) -> Result<Session, ConnectionAttemptError> {
        let route_count = self.shared.route_count();
        let Some(expected) = self.expected else {
            return self.connect_in_order(route_count).await;
        };
        if route_count < 2 {
            return self.connect_in_order(route_count).await;
        }
        let head_start = Instant::now() + Duration::from_millis(ROUTE_CHECK_HEAD_START_MS);
        let mut checks = FuturesUnordered::new();
        for index in 0..route_count {
            let http = self.shared.route_http(index);
            let expected = expected.to_owned();
            checks.push(async move { (index, http.host_answers(&expected).await) });
        }
        let mut results: Vec<Option<bool>> = vec![None; route_count];
        let mut silent: Vec<usize> = Vec::new();
        for index in 0..route_count {
            while results[index].is_none() {
                tokio::select! {
                    biased;
                    Some((done, answered)) = checks.next() => {
                        results[done] = Some(answered);
                    }
                    () = tokio::time::sleep_until(head_start) => break,
                }
            }
            if results[index] == Some(true) {
                if let Some(session) = self.attempt(index).await? {
                    return Ok(session);
                }
            } else {
                silent.push(index);
            }
        }
        // Checks already answered before this point keep route order.
        for &index in &silent {
            if results[index] == Some(true) {
                if let Some(session) = self.attempt(index).await? {
                    return Ok(session);
                }
            }
        }
        while let Some((index, answered)) = checks.next().await {
            results[index] = Some(answered);
            if answered {
                if let Some(session) = self.attempt(index).await? {
                    return Ok(session);
                }
            }
        }
        let still_silent: Vec<usize> = silent
            .into_iter()
            .filter(|index| results[*index] != Some(true))
            .collect();
        for index in still_silent {
            if let Some(session) = self.attempt(index).await? {
                return Ok(session);
            }
        }
        Err(self.failure())
    }

    async fn connect_in_order(
        &mut self,
        route_count: usize,
    ) -> Result<Session, ConnectionAttemptError> {
        for index in 0..route_count {
            if let Some(session) = self.attempt(index).await? {
                return Ok(session);
            }
        }
        Err(self.failure())
    }

    fn failure(&mut self) -> ConnectionAttemptError {
        let shared = self.shared;
        self.transient
            .take()
            .or(self.blocked.take())
            .unwrap_or_else(|| ConnectionAttemptError::setup_timeout(&lock(&shared.label)))
    }
}

/// `ConnectionDriver.connect`: authorize, open the socket, wait for the configuration.
async fn establish(
    shared: &Shared,
    plan: &AttemptPlan,
    synchronizing: &AtomicBool,
) -> Result<(Session, Vec<String>), ConnectionAttemptError> {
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
    let mut attempts = RouteAttempts {
        shared,
        expected: expected.as_deref(),
        synchronizing,
        report: &report,
        transient: None,
        blocked: None,
        refused: Vec::new(),
    };
    let session = attempts.connect().await?;
    Ok((session, attempts.refused))
}

async fn connect_route(
    shared: &Shared,
    index: usize,
    expected: Option<&str>,
    synchronizing: &AtomicBool,
    report: &impl Fn(ConnectionAttemptStage),
) -> Result<Session, ConnectionAttemptError> {
    let prepared = prepare(shared.route_http(index), expected).await?;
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
