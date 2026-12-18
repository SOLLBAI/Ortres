//! The supervisor's decisions, pure: constants, the published state, the retry ladder, how each
//! waiting point reads a signal, probe deadlines and route back-off. Nothing here sleeps, spawns
//! or reads a clock; callers pass `now` and random numbers in.
//!
//! Each `fn` names the TypeScript it ports from `supervisor.ts` (and `wakeups.ts`, `model.ts`).

/// `RETRY_BASE_DELAY_MS`
pub const RETRY_BASE_DELAY_MS: u64 = 1_000;
/// `RETRY_MAX_DELAY_MS`
pub const RETRY_MAX_DELAY_MS: u64 = 300_000;
/// `SESSION_LOSS_RETRY_DELAY_MS`
pub const SESSION_LOSS_RETRY_DELAY_MS: u64 = 250;
/// `APPROVAL_PENDING_RETRY_DELAY_MS`: someone is approving this device on the host; check back
/// soon rather than climbing the ladder.
pub const APPROVAL_PENDING_RETRY_DELAY_MS: u64 = 4_000;
/// `APPROVAL_PENDING_FAST_RETRIES`: a request lives 10 minutes; past that nobody is approving,
/// so a forgotten device backs off.
pub const APPROVAL_PENDING_FAST_RETRIES: u32 = 150;
/// `CONNECTION_ESTABLISHMENT_TIMEOUT`, per route.
pub const CONNECTION_ESTABLISHMENT_TIMEOUT_MS: u64 = 15_000;
/// `synchronizationTimeout`, per route that reached synchronizing.
pub const SYNCHRONIZATION_TIMEOUT_MS: u64 = 75_000;
/// `CONNECTION_PROBE_TIMEOUT`
pub const CONNECTION_PROBE_TIMEOUT_MS: u64 = 15_000;
/// `QUICK_CONNECTION_PROBE_TIMEOUT`
pub const QUICK_CONNECTION_PROBE_TIMEOUT_MS: u64 = 3_000;
/// `LONG_RESUME_PROBE_TIMEOUT`
pub const LONG_RESUME_PROBE_TIMEOUT_MS: u64 = 1_500;
/// `SILENT_SOCKET_CHECK_AFTER`
pub const SILENT_SOCKET_CHECK_AFTER_MS: u64 = 500;
/// `SILENT_SOCKET_RECHECK_EVERY`
pub const SILENT_SOCKET_RECHECK_EVERY_MS: u64 = 1_000;
/// `FRAME_CHECK_EVERY`
pub const FRAME_CHECK_EVERY_MS: u64 = 100;
/// `REMOTE_SILENT_SOCKET_AFTER`
pub const REMOTE_SILENT_SOCKET_AFTER_MS: u64 = 2_500;
/// `BACKOFF_RESET_AFTER_MS`
pub const BACKOFF_RESET_AFTER_MS: u64 = 30_000;
/// `BETTER_ROUTE_CHECK_INTERVAL_MS`
pub const BETTER_ROUTE_CHECK_INTERVAL_MS: u64 = 60_000;
/// `SILENT_ROUTE_BACKOFF_MAX_MS`
pub const SILENT_ROUTE_BACKOFF_MAX_MS: u64 = 1_800_000;
/// `BETTER_ROUTE_COOLDOWN_MS`
pub const BETTER_ROUTE_COOLDOWN_MS: u64 = 300_000;

const NANOS_PER_MILLI: u128 = 1_000_000;

/// `Math.round` for the non-negative values used here: round half up.
fn js_round(value: f64) -> u64 {
    // Delays are bounded by RETRY_MAX_DELAY_MS, so the cast cannot truncate.
    (value + 0.5).floor().max(0.0) as u64
}

/// `NetworkStatus` in `model.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkStatus {
    Unknown,
    Offline,
    Online,
}

/// `ConnectionWakeup` in `wakeups.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionWakeup {
    ApplicationActive,
    ApplicationActiveProbe,
    ApplicationActiveLong,
    ApplicationFocused,
    CredentialsChanged,
    NetworkChanged,
}

impl ConnectionWakeup {
    fn is_application_active(self) -> bool {
        matches!(
            self,
            Self::ApplicationActive | Self::ApplicationActiveProbe | Self::ApplicationActiveLong
        )
    }

    /// `resetsRetryBackoff`
    pub fn resets_retry_backoff(self) -> bool {
        self.is_application_active() || self == Self::NetworkChanged
    }

    /// `reachesConnectionSupervisor`: focus fires on every window switch, and any wakeup would
    /// arm a running probe's silent-socket check.
    pub fn reaches_connection_supervisor(self) -> bool {
        self != Self::ApplicationFocused
    }

    /// Whether the wakeup listener forgets silent routes before signalling: a long suspension can
    /// hide a network change the platform never reported.
    pub fn forgets_silent_routes(self) -> bool {
        matches!(self, Self::NetworkChanged | Self::ApplicationActiveLong)
    }
}

/// The `_tag` of a `ConnectionTarget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionTargetKind {
    Primary,
    Bearer,
    Relay,
    Ssh,
}

/// `ConnectionRouteKind` in `routes.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionRouteKind {
    Relay,
    Loopback,
    Lan,
    Tailnet,
    Vpn,
    Public,
    Ssh,
}

/// `SupervisorSignal`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorSignal {
    ConnectRequested,
    DisconnectRequested,
    RetryRequested,
    NetworkChanged(NetworkStatus),
    Wakeup(ConnectionWakeup),
    BetterRouteAvailable { route_id: String },
}

/// `ConnectionTransientReason` in `model.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionTransientReason {
    Network,
    Timeout,
    Transport,
    EndpointUnavailable,
    RelayUnavailable,
    RemoteUnavailable,
    SessionPending,
    ApprovalPending,
}

/// `ConnectionBlockedReason` in `model.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionBlockedReason {
    Authentication,
    Configuration,
    Permission,
    Unsupported,
}

/// `ConnectionAttemptError`: the fields the supervisor reads. The hop, cause, HTTP status and
/// translation fields of the TypeScript errors belong to the driver port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionAttemptError {
    Transient {
        reason: ConnectionTransientReason,
        detail: String,
    },
    Blocked {
        reason: ConnectionBlockedReason,
        detail: String,
    },
}

impl ConnectionAttemptError {
    fn is_approval_pending(&self) -> bool {
        matches!(
            self,
            Self::Transient {
                reason: ConnectionTransientReason::ApprovalPending,
                ..
            }
        )
    }

    /// `unexpectedFailure(target).error`
    pub fn unexpected(host: &str) -> Self {
        Self::Transient {
            reason: ConnectionTransientReason::Transport,
            detail: format!("{host} connection failed unexpectedly."),
        }
    }

    /// The setup timeout `runAttempt` reports when establishment runs out of time.
    pub fn setup_timeout(host: &str) -> Self {
        Self::Transient {
            reason: ConnectionTransientReason::Timeout,
            detail: format!("{host} did not respond during connection setup."),
        }
    }

    /// The failure `monitorConnectedLease` reports when a health check goes unanswered.
    pub fn health_check_timeout(host: &str) -> Self {
        Self::Transient {
            reason: ConnectionTransientReason::Timeout,
            detail: format!("{host} did not respond to a connection health check."),
        }
    }
}

/// `SupervisorConnectionPhase`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorConnectionPhase {
    Available,
    Offline,
    Connecting,
    Backoff,
    Connected,
    Blocked,
}

/// `ConnectionAttemptStage`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionAttemptStage {
    Preparing,
    Opening,
    Synchronizing,
}

/// `SupervisorConnectionState`: what the UI reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorConnectionState {
    pub desired: bool,
    pub network: NetworkStatus,
    pub phase: SupervisorConnectionPhase,
    pub stage: Option<ConnectionAttemptStage>,
    pub attempt: u32,
    pub generation: u64,
    pub last_failure: Option<ConnectionAttemptError>,
    /// Epoch milliseconds.
    pub retry_at: Option<u64>,
    /// While connected: saved routes whose host refused this device's credential on the way.
    pub refused_route_ids: Vec<String>,
}

/// `SupervisorIntent`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorIntent {
    pub desired: bool,
    pub network: NetworkStatus,
}

/// `availableState`
pub fn available_state(intent: SupervisorIntent, generation: u64) -> SupervisorConnectionState {
    SupervisorConnectionState {
        desired: false,
        network: intent.network,
        phase: SupervisorConnectionPhase::Available,
        stage: None,
        attempt: 0,
        generation,
        last_failure: None,
        retry_at: None,
        refused_route_ids: Vec::new(),
    }
}

/// `offlineState`
pub fn offline_state(
    intent: SupervisorIntent,
    generation: u64,
    attempt: u32,
    last_failure: Option<ConnectionAttemptError>,
) -> SupervisorConnectionState {
    SupervisorConnectionState {
        desired: true,
        network: intent.network,
        phase: SupervisorConnectionPhase::Offline,
        stage: None,
        attempt,
        generation,
        last_failure,
        retry_at: None,
        refused_route_ids: Vec::new(),
    }
}

/// `connectingState`; the TypeScript's default stage is `Preparing`.
pub fn connecting_state(
    intent: SupervisorIntent,
    generation: u64,
    attempt: u32,
    last_failure: Option<ConnectionAttemptError>,
    stage: ConnectionAttemptStage,
) -> SupervisorConnectionState {
    SupervisorConnectionState {
        desired: true,
        network: intent.network,
        phase: SupervisorConnectionPhase::Connecting,
        stage: Some(stage),
        attempt,
        generation,
        last_failure,
        retry_at: None,
        refused_route_ids: Vec::new(),
    }
}

/// The state a new connected session publishes.
pub fn connected_state(
    intent: SupervisorIntent,
    generation: u64,
    attempt: u32,
    refused_route_ids: Vec<String>,
) -> SupervisorConnectionState {
    SupervisorConnectionState {
        desired: true,
        network: intent.network,
        phase: SupervisorConnectionPhase::Connected,
        stage: None,
        attempt,
        generation,
        last_failure: None,
        retry_at: None,
        refused_route_ids,
    }
}

/// The state `make` starts with.
pub fn initial_state(intent: SupervisorIntent) -> SupervisorConnectionState {
    if !intent.desired {
        available_state(intent, 0)
    } else if intent.network == NetworkStatus::Offline {
        offline_state(intent, 0, 0, None)
    } else {
        connecting_state(intent, 0, 1, None, ConnectionAttemptStage::Preparing)
    }
}

/// `targetNetwork`: the primary environment served this client or runs beside it on loopback,
/// so the device reporting offline (often wrongly) never parks it.
pub fn target_network(network: NetworkStatus, target: ConnectionTargetKind) -> NetworkStatus {
    if network == NetworkStatus::Offline && target == ConnectionTargetKind::Primary {
        NetworkStatus::Unknown
    } else {
        network
    }
}

/// `retryDelayMs`: half the ceiling plus a random half, the ceiling doubling from 2 s to 5 min.
pub fn retry_delay_ms(failure_count: u32, random: f64) -> u64 {
    let exponent = i32::try_from(failure_count.saturating_add(1)).unwrap_or(i32::MAX);
    let ceiling = (RETRY_MAX_DELAY_MS as f64).min(RETRY_BASE_DELAY_MS as f64 * 2f64.powi(exponent));
    js_round(ceiling / 2.0 + (ceiling / 2.0) * random)
}

/// The retry after the first loss of a live session: almost at once.
pub fn session_loss_retry_delay_ms(random: f64) -> u64 {
    js_round(SESSION_LOSS_RETRY_DELAY_MS as f64 * (0.5 + random / 2.0))
}

/// `SilentRoute`: a better route whose reachability check went unanswered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilentRoute {
    pub failures: u32,
    /// Monotonic nanoseconds before which the route is not checked again.
    pub until_ns: u128,
}

/// `backOffSilentRoute`: each check of a dead route can wait out the full probe timeout, so a
/// route that keeps failing is checked half as often each time.
pub fn back_off_silent_route(previous: Option<SilentRoute>, now_ns: u128) -> SilentRoute {
    let failures = previous.map_or(0, |route| route.failures) + 1;
    let doubled = BETTER_ROUTE_CHECK_INTERVAL_MS
        .checked_shl(failures)
        .filter(|delay| delay >> failures == BETTER_ROUTE_CHECK_INTERVAL_MS)
        .unwrap_or(u64::MAX);
    let delay_ms = SILENT_ROUTE_BACKOFF_MAX_MS.min(doubled);
    SilentRoute {
        failures,
        until_ns: now_ns + u128::from(delay_ms) * NANOS_PER_MILLI,
    }
}

/// `mergeRefusedRoutes`: `known` then `refused`, without repeats, filtered by `keep`. `changed`
/// is false when that equals `known`, where the TypeScript returns `known` itself so callers
/// skip a state publish.
pub fn merge_refused_routes(
    known: &[String],
    refused: &[String],
    keep: impl Fn(&str) -> bool,
) -> (Vec<String>, bool) {
    let mut next: Vec<String> = Vec::with_capacity(known.len() + refused.len());
    for id in known.iter().chain(refused) {
        if !next.contains(id) {
            next.push(id.clone());
        }
    }
    next.retain(|id| keep(id));
    let changed = next.as_slice() != known;
    (next, changed)
}

/// When a better route that answered its check landed elsewhere, it is skipped until this
/// monotonic time (`BETTER_ROUTE_COOLDOWN_MS`).
pub fn route_cooldown_until_ns(now_ns: u128) -> u128 {
    now_ns + u128::from(BETTER_ROUTE_COOLDOWN_MS) * NANOS_PER_MILLI
}

/// Whether a better-route check may try a route now: past its cooldown and its silent back-off.
pub fn route_checkable(
    cooldown_until_ns: Option<u128>,
    silent: Option<SilentRoute>,
    now_ns: u128,
) -> bool {
    cooldown_until_ns.unwrap_or(0) <= now_ns && silent.map_or(0, |route| route.until_ns) <= now_ns
}

/// The establishment budget in `runAttempt`: each route may use the full setup time before the
/// next is tried, and each route that reached synchronizing adds its own snapshot budget.
pub fn establishment_budget_ms(route_count: usize, synchronized_routes: u32) -> u64 {
    let routes = u64::try_from(route_count).unwrap_or(u64::MAX);
    CONNECTION_ESTABLISHMENT_TIMEOUT_MS
        .saturating_mul(routes)
        .saturating_add(SYNCHRONIZATION_TIMEOUT_MS.saturating_mul(u64::from(synchronized_routes)))
}

/// Whether the setup clock stops while preparing: the desktop bounds SSH preparation, which may
/// download a server release, so for SSH-only entries the clock stops.
pub fn establishment_pauses_while_preparing(routes: &[ConnectionRouteKind]) -> bool {
    routes
        .iter()
        .all(|route| *route == ConnectionRouteKind::Ssh)
}

// ---------------------------------------------------------------------------------------------
// Reading signals. Each function is one of the TypeScript loops that take from the signal queue;
// `None` means "keep waiting".

/// What interrupts a running attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstablishmentInterrupt {
    /// Restart the retry ladder (the attempt was likely stuck, not failing).
    pub reset_retry: bool,
    /// Log "Managed relay account changed; restarting the environment connection."
    pub relay_account_changed: bool,
}

/// The state `waitForEstablishmentInterrupt` keeps between signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstablishmentWatch {
    pub target: ConnectionTargetKind,
    pub uses_relay: bool,
    pub ignore_offline: bool,
    /// Starts as "the device reports offline" when the attempt starts.
    pub device_offline: bool,
}

impl EstablishmentWatch {
    /// `waitForEstablishmentInterrupt`, one signal at a time. `retry_flag_set` is the value of
    /// `resetRetryState` when the signal is read: once the loop has taken a retry's flag, the
    /// running attempt is the one the retry asked for.
    pub fn read(
        &mut self,
        signal: &SupervisorSignal,
        retry_flag_set: bool,
    ) -> Option<EstablishmentInterrupt> {
        let interrupt = |reset_retry| {
            Some(EstablishmentInterrupt {
                reset_retry,
                relay_account_changed: false,
            })
        };
        match signal {
            SupervisorSignal::DisconnectRequested => interrupt(false),
            SupervisorSignal::RetryRequested => {
                if retry_flag_set {
                    interrupt(false)
                } else {
                    None
                }
            }
            SupervisorSignal::NetworkChanged(network) => {
                if self.target != ConnectionTargetKind::Primary {
                    if *network == NetworkStatus::Offline && !self.ignore_offline {
                        return interrupt(false);
                    }
                } else if *network == NetworkStatus::Offline {
                    // A primary attempt keeps running through an offline report, so the network
                    // returning restarts it in case it stalled meanwhile.
                    self.device_offline = true;
                } else if self.device_offline {
                    return interrupt(true);
                }
                None
            }
            SupervisorSignal::ConnectRequested | SupervisorSignal::BetterRouteAvailable { .. } => {
                None
            }
            SupervisorSignal::Wakeup(reason) => match reason {
                // An attempt that ran into a long suspension is likely stuck.
                ConnectionWakeup::ApplicationActiveLong => interrupt(true),
                ConnectionWakeup::CredentialsChanged if self.uses_relay => {
                    Some(EstablishmentInterrupt {
                        reset_retry: false,
                        relay_account_changed: true,
                    })
                }
                _ => None,
            },
        }
    }
}

/// `connectedLeaseEnd`: why a signal ends a live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseEnd {
    /// An explicit disconnect.
    Disconnected,
    /// The managed relay account changed; only a session over Ortres Connect holds the old
    /// account's credential.
    RelayAccountChanged,
    /// A better route answered: prefer it for the next attempt and restart the retry ladder.
    SwitchRoute { route_id: String },
}

impl LeaseEnd {
    /// `end === "reset"`: whether the next attempt starts a fresh retry ladder.
    pub fn resets_retry(&self) -> bool {
        matches!(self, Self::SwitchRoute { .. })
    }
}

/// `connectedLeaseEnd`
pub fn connected_lease_end(signal: &SupervisorSignal, lease_is_relay: bool) -> Option<LeaseEnd> {
    match signal {
        SupervisorSignal::DisconnectRequested => Some(LeaseEnd::Disconnected),
        SupervisorSignal::BetterRouteAvailable { route_id } => Some(LeaseEnd::SwitchRoute {
            route_id: route_id.clone(),
        }),
        SupervisorSignal::Wakeup(ConnectionWakeup::CredentialsChanged) if lease_is_relay => {
            Some(LeaseEnd::RelayAccountChanged)
        }
        _ => None,
    }
}

/// Whether a signal on a live session asks for a better-route check: the network coming back
/// or a wakeup that resets the retry ladder.
pub fn requests_better_route_check(signal: &SupervisorSignal) -> bool {
    match signal {
        SupervisorSignal::NetworkChanged(network) => *network != NetworkStatus::Offline,
        SupervisorSignal::Wakeup(reason) => reason.resets_retry_backoff(),
        _ => false,
    }
}

/// `isLongResume`
pub fn is_long_resume(signal: &SupervisorSignal) -> bool {
    *signal == SupervisorSignal::Wakeup(ConnectionWakeup::ApplicationActiveLong)
}

/// `isForegroundProbe`: the web and desktop foreground probe, which tolerates one miss.
pub fn is_foreground_probe(signal: &SupervisorSignal) -> bool {
    *signal == SupervisorSignal::Wakeup(ConnectionWakeup::ApplicationActive)
}

/// `answersQuickly`: only loopback and LAN answer within 3 seconds reliably.
pub fn answers_quickly(route: Option<ConnectionRouteKind>) -> bool {
    matches!(
        route,
        Some(ConnectionRouteKind::Loopback | ConnectionRouteKind::Lan)
    )
}

/// `probeTimeoutFor`: how long a live session's probe may take for this signal, or `None` when
/// the signal does not probe.
pub fn probe_timeout_ms(
    signal: &SupervisorSignal,
    route: Option<ConnectionRouteKind>,
) -> Option<u64> {
    match signal {
        SupervisorSignal::RetryRequested => Some(QUICK_CONNECTION_PROBE_TIMEOUT_MS),
        SupervisorSignal::NetworkChanged(network) => {
            // A loopback socket does not depend on the device's physical network.
            if route == Some(ConnectionRouteKind::Loopback) {
                return None;
            }
            (*network == NetworkStatus::Offline).then_some(QUICK_CONNECTION_PROBE_TIMEOUT_MS)
        }
        SupervisorSignal::Wakeup(reason) => match reason {
            ConnectionWakeup::NetworkChanged if route == Some(ConnectionRouteKind::Loopback) => {
                None
            }
            ConnectionWakeup::ApplicationActive => Some(CONNECTION_PROBE_TIMEOUT_MS),
            // After a long suspension the data on screen is stale, so a slow answer reconnects
            // as quickly as a missing one.
            ConnectionWakeup::ApplicationActiveLong => Some(LONG_RESUME_PROBE_TIMEOUT_MS),
            ConnectionWakeup::ApplicationActiveProbe | ConnectionWakeup::NetworkChanged => {
                Some(if answers_quickly(route) {
                    QUICK_CONNECTION_PROBE_TIMEOUT_MS
                } else {
                    CONNECTION_PROBE_TIMEOUT_MS
                })
            }
            ConnectionWakeup::ApplicationFocused | ConnectionWakeup::CredentialsChanged => None,
        },
        SupervisorSignal::ConnectRequested
        | SupervisorSignal::DisconnectRequested
        | SupervisorSignal::BetterRouteAvailable { .. } => None,
    }
}

/// How long the silent-socket check waits after the host answered while the socket stayed
/// silent, `silent_for_ms` after the check started: a remote socket must stay silent 2.5 s, as
/// one lost packet off the LAN can stall a live socket for a second, except after a long resume.
pub fn remaining_silence_ms(
    route: Option<ConnectionRouteKind>,
    long_resume: bool,
    silent_for_ms: u64,
) -> u64 {
    if answers_quickly(route) || long_resume {
        0
    } else {
        REMOTE_SILENT_SOCKET_AFTER_MS.saturating_sub(silent_for_ms)
    }
}

/// `waitForRetrySignal`'s signal loop: `Some(application_activated)` ends the back-off wait.
pub fn retry_wait_ends(signal: &SupervisorSignal) -> Option<bool> {
    match signal {
        SupervisorSignal::Wakeup(reason) => Some(reason.resets_retry_backoff()),
        SupervisorSignal::ConnectRequested
        | SupervisorSignal::DisconnectRequested
        | SupervisorSignal::RetryRequested
        | SupervisorSignal::NetworkChanged(_) => Some(false),
        SupervisorSignal::BetterRouteAvailable { .. } => None,
    }
}

/// `waitForSignal`: any signal but a better route ends an idle, offline or blocked wait;
/// `Some(application_activated)`.
pub fn idle_wait_ends(signal: &SupervisorSignal) -> Option<bool> {
    match signal {
        SupervisorSignal::BetterRouteAvailable { .. } => None,
        SupervisorSignal::Wakeup(reason) => Some(reason.resets_retry_backoff()),
        _ => Some(false),
    }
}

// ---------------------------------------------------------------------------------------------
// The run loop.

/// How an attempt ended (`AttemptOutcome`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptOutcome {
    /// Interrupted by a signal, or a live session ended on purpose.
    Interrupted {
        /// A session came up.
        established: bool,
        /// It stayed up `BACKOFF_RESET_AFTER_MS` or longer.
        stable: bool,
        /// Restart the retry ladder and treat the next attempt as a replacement.
        reset_retry: bool,
    },
    Failure {
        established: bool,
        stable: bool,
        error: ConnectionAttemptError,
    },
}

/// What the run loop does next (one pass of `run`'s `for (;;)` before the attempt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopStep {
    /// Not desired: clear the lease, publish, wait for a signal (`idle_wait_ends`).
    Idle(SupervisorConnectionState),
    /// Offline: clear the lease, publish, wait for a signal (`idle_wait_ends`), then
    /// `RetryLoop::wait_ended`.
    Offline(SupervisorConnectionState),
    /// Run an attempt.
    Attempt(AttemptPlan),
}

/// The arguments of `runAttempt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptPlan {
    pub attempt: u32,
    pub next_generation: u64,
    /// Shown while the attempt runs, so the latest failure stays visible.
    pub last_failure: Option<ConnectionAttemptError>,
    /// The platform's offline report can stay wrong after the network is back, so an explicit
    /// retry or a replacement still tries.
    pub ignore_offline: bool,
}

/// What the run loop does after an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterAttempt {
    /// Start the next pass at once.
    Continue,
    /// Publish, wait for a signal (`idle_wait_ends`), then `RetryLoop::wait_ended`.
    Blocked(SupervisorConnectionState),
    /// A probe went unanswered: publish and start the next pass at once.
    Reconnect(SupervisorConnectionState),
    /// Publish, wait `delay_ms` or a signal (`retry_wait_ends`), then `RetryLoop::wait_ended`.
    Backoff {
        state: SupervisorConnectionState,
        delay_ms: u64,
    },
}

/// The retry ladder of `run`, kept across passes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetryLoop {
    failure_count: u32,
    /// Approval waits count as attempts but not toward backoff, so a later outage starts low.
    backoff_failures: u32,
    approval_waits: u32,
    latest_failure: Option<ConnectionAttemptError>,
    replacing: bool,
    /// Advanced as a session goes live and kept across loop restarts, so no two sessions share
    /// one.
    generation: u64,
}

impl RetryLoop {
    pub fn new() -> Self {
        Self::default()
    }

    /// The generation of the latest session.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn reset_ladder(&mut self) {
        self.failure_count = 0;
        self.backoff_failures = 0;
        self.approval_waits = 0;
    }

    /// The start of a pass. `retry_requested` is the `resetRetryState` flag, taken (cleared) by
    /// the caller.
    pub fn begin(&mut self, intent: SupervisorIntent, retry_requested: bool) -> LoopStep {
        if retry_requested {
            self.reset_ladder();
            self.latest_failure = None;
        }
        if !intent.desired {
            self.reset_ladder();
            self.latest_failure = None;
            return LoopStep::Idle(available_state(intent, self.generation));
        }
        let ignore_offline = self.replacing || retry_requested;
        if intent.network == NetworkStatus::Offline && !ignore_offline {
            return LoopStep::Offline(offline_state(
                intent,
                self.generation,
                self.failure_count + 1,
                self.latest_failure.clone(),
            ));
        }
        LoopStep::Attempt(AttemptPlan {
            attempt: self.failure_count + 1,
            next_generation: self.generation + 1,
            last_failure: self.latest_failure.clone(),
            ignore_offline,
        })
    }

    /// A session went live for `plan`; the shell publishes `connected_state` with it.
    pub fn connected(&mut self, plan: &AttemptPlan) {
        self.generation = plan.next_generation;
    }

    /// After an attempt. `failed_probe` is the `probeUnanswered` flag, taken by the caller;
    /// `intent` is read after the attempt; `random` is called only when a delay needs it, as
    /// `Random.next` is.
    pub fn finish(
        &mut self,
        plan: &AttemptPlan,
        outcome: AttemptOutcome,
        failed_probe: bool,
        intent: SupervisorIntent,
        now_ms: u64,
        mut random: impl FnMut() -> f64,
    ) -> AfterAttempt {
        self.replacing = false;
        let (established, stable) = match &outcome {
            AttemptOutcome::Interrupted {
                established,
                stable,
                ..
            }
            | AttemptOutcome::Failure {
                established,
                stable,
                ..
            } => (*established, *stable),
        };
        if established {
            // A session came up, so no earlier failure describes the connection. Losing a live
            // session is not a failed connection either: its replacement reports no failure
            // until it fails itself.
            self.latest_failure = None;
            if stable {
                self.reset_ladder();
            }
        }
        let error = match outcome {
            AttemptOutcome::Interrupted { reset_retry, .. } => {
                if reset_retry {
                    self.reset_ladder();
                    self.replacing = true;
                }
                return AfterAttempt::Continue;
            }
            AttemptOutcome::Failure { error, .. } => error,
        };
        if !established {
            self.latest_failure = Some(error.clone());
        }
        if matches!(error, ConnectionAttemptError::Blocked { .. }) {
            return AfterAttempt::Blocked(SupervisorConnectionState {
                desired: intent.desired,
                network: intent.network,
                phase: SupervisorConnectionPhase::Blocked,
                stage: None,
                attempt: plan.attempt,
                generation: self.generation,
                last_failure: Some(error),
                retry_at: None,
                refused_route_ids: Vec::new(),
            });
        }
        if failed_probe {
            self.reset_ladder();
            return AfterAttempt::Reconnect(connecting_state(
                intent,
                self.generation,
                1,
                self.latest_failure.clone(),
                ConnectionAttemptStage::Preparing,
            ));
        }
        // The first loss of a live session retries almost at once; the ladder still counts it,
        // so a host that keeps dropping sessions backs off.
        let first_loss = established && self.failure_count == 0;
        self.failure_count += 1;
        let approval_pending = error.is_approval_pending();
        if approval_pending {
            self.approval_waits += 1;
        }
        let awaiting_approval =
            approval_pending && self.approval_waits <= APPROVAL_PENDING_FAST_RETRIES;
        if !awaiting_approval {
            self.backoff_failures += 1;
        }
        let delay_ms = if awaiting_approval {
            APPROVAL_PENDING_RETRY_DELAY_MS
        } else if first_loss {
            session_loss_retry_delay_ms(random())
        } else if approval_pending {
            APPROVAL_PENDING_RETRY_DELAY_MS.max(retry_delay_ms(self.backoff_failures - 1, random()))
        } else {
            retry_delay_ms(self.backoff_failures - 1, random())
        };
        AfterAttempt::Backoff {
            state: SupervisorConnectionState {
                desired: intent.desired,
                network: intent.network,
                phase: SupervisorConnectionPhase::Backoff,
                stage: None,
                attempt: plan.attempt,
                generation: self.generation,
                last_failure: self.latest_failure.clone(),
                retry_at: Some(now_ms + delay_ms),
                refused_route_ids: Vec::new(),
            },
            delay_ms,
        }
    }

    /// After an offline, blocked or back-off wait: an application activation (or a network
    /// change) restarts the ladder.
    pub fn wait_ended(&mut self, application_activated: bool) {
        if application_activated {
            self.reset_ladder();
        }
    }
}

/// The state published when the run loop itself fails and restarts: a restarted loop has
/// forgotten its ladder, so it waits out the ladder's ceiling unless a signal cuts the wait
/// short (`waitForRetrySignal(RETRY_MAX_DELAY_MS)`).
pub fn restarted_loop_state(
    intent: SupervisorIntent,
    generation: u64,
    host: &str,
    now_ms: u64,
) -> SupervisorConnectionState {
    let last_failure = ConnectionAttemptError::unexpected(host);
    if !intent.desired {
        available_state(intent, generation)
    } else if intent.network == NetworkStatus::Offline {
        offline_state(intent, generation, 1, Some(last_failure))
    } else {
        SupervisorConnectionState {
            desired: true,
            network: intent.network,
            phase: SupervisorConnectionPhase::Backoff,
            stage: None,
            attempt: 1,
            generation,
            last_failure: Some(last_failure),
            retry_at: Some(now_ms + RETRY_MAX_DELAY_MS),
            refused_route_ids: Vec::new(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const ONLINE: SupervisorIntent = SupervisorIntent {
        desired: true,
        network: NetworkStatus::Online,
    };
    const OFFLINE: SupervisorIntent = SupervisorIntent {
        desired: true,
        network: NetworkStatus::Offline,
    };
    const NOW: u64 = 1_792_713_600_000;

    fn transient(detail: &str) -> ConnectionAttemptError {
        ConnectionAttemptError::Transient {
            reason: ConnectionTransientReason::Transport,
            detail: detail.to_owned(),
        }
    }

    fn approval_pending() -> ConnectionAttemptError {
        ConnectionAttemptError::Transient {
            reason: ConnectionTransientReason::ApprovalPending,
            detail: "Approve this device on Mac mini. It shows code K7QM-2XFD.".to_owned(),
        }
    }

    fn failed(error: ConnectionAttemptError) -> AttemptOutcome {
        AttemptOutcome::Failure {
            established: false,
            stable: false,
            error,
        }
    }

    fn plan(retry: &mut RetryLoop, intent: SupervisorIntent, retry_requested: bool) -> AttemptPlan {
        match retry.begin(intent, retry_requested) {
            LoopStep::Attempt(plan) => plan,
            other => panic!("expected an attempt, got {other:?}"),
        }
    }

    /// One failed attempt; the back-off delay and the published state.
    fn fail_once(
        retry: &mut RetryLoop,
        error: ConnectionAttemptError,
        random: f64,
    ) -> (u64, SupervisorConnectionState) {
        let plan = plan(retry, ONLINE, false);
        match retry.finish(&plan, failed(error), false, ONLINE, NOW, || random) {
            AfterAttempt::Backoff { state, delay_ms } => (delay_ms, state),
            other => panic!("expected a back-off, got {other:?}"),
        }
    }

    // Pure helpers, expected values from the TypeScript under Node 24.

    #[test]
    fn supervisor_retry_delay_matches_typescript() {
        let randoms = [0.0, 0.25, 0.5, 0.999, 1.0, 0.123_456_789];
        let expected: [(u32, [u64; 6]); 10] = [
            (0, [1000, 1250, 1500, 1999, 2000, 1123]),
            (1, [2000, 2500, 3000, 3998, 4000, 2247]),
            (2, [4000, 5000, 6000, 7996, 8000, 4494]),
            (3, [8000, 10000, 12000, 15992, 16000, 8988]),
            (5, [32000, 40000, 48000, 63968, 64000, 35951]),
            (7, [128000, 160000, 192000, 255872, 256000, 143802]),
            (8, [150000, 187500, 225000, 299850, 300000, 168519]),
            (9, [150000, 187500, 225000, 299850, 300000, 168519]),
            (10, [150000, 187500, 225000, 299850, 300000, 168519]),
            (20, [150000, 187500, 225000, 299850, 300000, 168519]),
        ];
        for (failures, delays) in expected {
            for (random, delay) in randoms.iter().zip(delays) {
                assert_eq!(
                    retry_delay_ms(failures, *random),
                    delay,
                    "{failures} {random}"
                );
            }
        }
        assert_eq!(retry_delay_ms(u32::MAX, 1.0), 300_000);
        for (random, delay) in [(0.0, 125), (0.5, 188), (1.0, 250), (0.999, 250)] {
            assert_eq!(session_loss_retry_delay_ms(random), delay, "{random}");
        }
    }

    #[test]
    fn supervisor_backs_off_silent_routes_like_typescript() {
        let mut previous = None;
        let mut seen = Vec::new();
        for _ in 0..7 {
            let next = back_off_silent_route(previous, 1_000_000_000);
            seen.push((next.failures, next.until_ns));
            previous = Some(next);
        }
        assert_eq!(
            seen,
            vec![
                (1, 121_000_000_000),
                (2, 241_000_000_000),
                (3, 481_000_000_000),
                (4, 961_000_000_000),
                (5, 1_801_000_000_000),
                (6, 1_801_000_000_000),
                (7, 1_801_000_000_000),
            ]
        );
        let far = SilentRoute {
            failures: 200,
            until_ns: 0,
        };
        assert_eq!(
            back_off_silent_route(Some(far), 0).until_ns,
            1_800_000_000_000
        );
        assert!(route_checkable(None, None, 5));
        assert!(!route_checkable(Some(6), None, 5));
        assert!(!route_checkable(
            None,
            Some(SilentRoute {
                failures: 1,
                until_ns: 6
            }),
            5
        ));
        assert!(route_checkable(
            Some(5),
            Some(SilentRoute {
                failures: 1,
                until_ns: 5
            }),
            5
        ));
        assert_eq!(route_cooldown_until_ns(1), 300_000_000_001);
    }

    #[test]
    fn supervisor_merges_refused_routes_like_typescript() {
        let ids = |values: &[&str]| values.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let known = ids(&["a", "b"]);
        assert_eq!(
            merge_refused_routes(&known, &ids(&["a"]), |_| true),
            (known.clone(), false)
        );
        assert_eq!(
            merge_refused_routes(&known, &ids(&["c", "a", "c"]), |_| true),
            (ids(&["a", "b", "c"]), true)
        );
        assert_eq!(
            merge_refused_routes(&known, &ids(&["c"]), |id| id != "a"),
            (ids(&["b", "c"]), true)
        );
        assert_eq!(
            merge_refused_routes(&known, &ids(&["c"]), |id| id != "b"),
            (ids(&["a", "c"]), true)
        );
    }

    #[test]
    fn supervisor_budgets_establishment_per_route_and_synchronized_route() {
        assert_eq!(establishment_budget_ms(1, 0), 15_000);
        assert_eq!(establishment_budget_ms(3, 0), 45_000);
        assert_eq!(establishment_budget_ms(2, 1), 105_000);
        assert!(establishment_pauses_while_preparing(&[
            ConnectionRouteKind::Ssh
        ]));
        assert!(!establishment_pauses_while_preparing(&[
            ConnectionRouteKind::Ssh,
            ConnectionRouteKind::Lan
        ]));
    }

    #[test]
    fn supervisor_wakeups_classify_like_typescript() {
        use ConnectionWakeup as W;
        let all = [
            W::ApplicationActive,
            W::ApplicationActiveProbe,
            W::ApplicationActiveLong,
            W::ApplicationFocused,
            W::CredentialsChanged,
            W::NetworkChanged,
        ];
        let resets: Vec<bool> = all
            .iter()
            .map(|wakeup| wakeup.resets_retry_backoff())
            .collect();
        assert_eq!(resets, vec![true, true, true, false, false, true]);
        let reaches: Vec<bool> = all
            .iter()
            .map(|wakeup| wakeup.reaches_connection_supervisor())
            .collect();
        assert_eq!(reaches, vec![true, true, true, false, true, true]);
        let forgets: Vec<bool> = all
            .iter()
            .map(|wakeup| wakeup.forgets_silent_routes())
            .collect();
        assert_eq!(forgets, vec![false, false, true, false, false, true]);
    }

    // States.

    #[test]
    fn supervisor_starts_available_offline_or_connecting() {
        let idle = SupervisorIntent {
            desired: false,
            network: NetworkStatus::Online,
        };
        assert_eq!(
            initial_state(idle).phase,
            SupervisorConnectionPhase::Available
        );
        assert_eq!(
            initial_state(OFFLINE).phase,
            SupervisorConnectionPhase::Offline
        );
        assert_eq!(initial_state(OFFLINE).attempt, 0);
        let connecting = initial_state(ONLINE);
        assert_eq!(connecting.phase, SupervisorConnectionPhase::Connecting);
        assert_eq!(connecting.stage, Some(ConnectionAttemptStage::Preparing));
        assert_eq!(connecting.attempt, 1);
        // The primary environment never parks on the device's offline report.
        assert_eq!(
            target_network(NetworkStatus::Offline, ConnectionTargetKind::Primary),
            NetworkStatus::Unknown
        );
        assert_eq!(
            target_network(NetworkStatus::Offline, ConnectionTargetKind::Relay),
            NetworkStatus::Offline
        );
    }

    // The run loop, after the cases of `supervisor.test.ts` it decides.

    #[test]
    fn supervisor_does_not_attempt_a_connection_until_it_is_desired() {
        let mut retry = RetryLoop::new();
        let idle = SupervisorIntent {
            desired: false,
            network: NetworkStatus::Online,
        };
        assert_eq!(
            retry.begin(idle, false),
            LoopStep::Idle(available_state(idle, 0))
        );
        let attempt = plan(&mut retry, ONLINE, false);
        assert_eq!(attempt.attempt, 1);
        assert_eq!(attempt.next_generation, 1);
    }

    #[test]
    fn supervisor_waits_while_offline_and_an_explicit_retry_still_tries() {
        let mut retry = RetryLoop::new();
        assert_eq!(
            retry.begin(OFFLINE, false),
            LoopStep::Offline(offline_state(OFFLINE, 0, 1, None))
        );
        // The platform's offline report can stay wrong, so an explicit retry tries anyway.
        let attempt = plan(&mut retry, OFFLINE, true);
        assert!(attempt.ignore_offline);
    }

    #[test]
    fn supervisor_keeps_the_latest_failure_visible_throughout_the_next_attempt() {
        let mut retry = RetryLoop::new();
        let error = transient("Relay connection timed out.");
        let (_, state) = fail_once(&mut retry, error.clone(), 0.5);
        assert_eq!(state.last_failure, Some(error.clone()));
        assert_eq!(state.retry_at, Some(NOW + 1500));
        let next = plan(&mut retry, ONLINE, false);
        assert_eq!(next.attempt, 2);
        assert_eq!(next.last_failure, Some(error));
        // An explicit retry starts a fresh ladder without the old failure.
        let fresh = plan(&mut retry, ONLINE, true);
        assert_eq!(fresh.attempt, 1);
        assert_eq!(fresh.last_failure, None);
    }

    #[test]
    fn supervisor_backs_off_with_doubling_delays() {
        let mut retry = RetryLoop::new();
        let delays: Vec<u64> = (0..10)
            .map(|_| fail_once(&mut retry, transient("down"), 1.0).0)
            .collect();
        assert_eq!(
            delays,
            vec![
                2000, 4000, 8000, 16000, 32000, 64000, 128000, 256000, 300000, 300000
            ]
        );
        // An application activation during the wait restarts the ladder.
        retry.wait_ended(true);
        assert_eq!(fail_once(&mut retry, transient("down"), 1.0).0, 2000);
    }

    #[test]
    fn supervisor_checks_back_on_a_pending_approval_every_few_seconds_instead_of_backing_off() {
        let mut retry = RetryLoop::new();
        for attempt in 1..=8 {
            let (delay, state) = fail_once(&mut retry, approval_pending(), 0.999);
            assert_eq!(delay, 4_000);
            assert_eq!(state.attempt, attempt);
            assert_eq!(state.retry_at, Some(NOW + 4_000));
        }
        // The waits do not count toward backoff, so an outage right after starts at the bottom.
        let (delay, state) = fail_once(&mut retry, transient("Relay connection timed out."), 0.999);
        assert_eq!(state.attempt, 9);
        assert!(delay <= 2_000);
    }

    #[test]
    fn supervisor_backs_off_a_device_nobody_approved_once_its_request_has_expired() {
        for random in [0.0, 0.5, 1.0] {
            let mut retry = RetryLoop::new();
            let delays: Vec<u64> = (0..156)
                .map(|_| fail_once(&mut retry, approval_pending(), random).0)
                .collect();
            // Ten minutes of 4 s checks, then backoff that never polls faster than that.
            assert!(delays[..150].iter().all(|delay| *delay == 4_000));
            assert!(delays[150..].iter().all(|delay| *delay >= 4_000));
            assert!(*delays.last().unwrap() >= 32_000, "{random}");
        }
    }

    #[test]
    fn supervisor_draws_random_numbers_only_for_delays_that_use_them() {
        let mut retry = RetryLoop::new();
        let plan = plan(&mut retry, ONLINE, false);
        let mut draws = 0;
        retry.finish(
            &plan,
            failed(approval_pending()),
            false,
            ONLINE,
            NOW,
            || {
                draws += 1;
                0.5
            },
        );
        assert_eq!(draws, 0);
    }

    #[test]
    fn supervisor_treats_an_involuntary_session_close_as_transient_and_reconnects() {
        let mut retry = RetryLoop::new();
        let attempt = plan(&mut retry, ONLINE, false);
        retry.connected(&attempt);
        let closed = AttemptOutcome::Failure {
            established: true,
            stable: false,
            error: transient("Socket closed."),
        };
        let AfterAttempt::Backoff { state, delay_ms } =
            retry.finish(&attempt, closed, false, ONLINE, NOW, || 0.0)
        else {
            panic!("expected a back-off");
        };
        // The first loss of a live session retries almost at once.
        assert_eq!(delay_ms, 125);
        assert_eq!(state.generation, 1);
        // Losing a live session is not a failed connection.
        assert_eq!(state.last_failure, None);
        let next = plan(&mut retry, ONLINE, false);
        assert_eq!(next.attempt, 2);
        assert_eq!(next.next_generation, 2);
        // A second loss climbs the ladder.
        retry.connected(&next);
        let again = AttemptOutcome::Failure {
            established: true,
            stable: false,
            error: transient("Socket closed."),
        };
        let AfterAttempt::Backoff { delay_ms, .. } =
            retry.finish(&next, again, false, ONLINE, NOW, || 0.0)
        else {
            panic!("expected a back-off");
        };
        assert_eq!(delay_ms, 2_000);
    }

    #[test]
    fn supervisor_resets_the_ladder_after_a_stable_session() {
        let mut retry = RetryLoop::new();
        fail_once(&mut retry, transient("down"), 1.0);
        fail_once(&mut retry, transient("down"), 1.0);
        let attempt = plan(&mut retry, ONLINE, false);
        assert_eq!(attempt.attempt, 3);
        retry.connected(&attempt);
        let lost = AttemptOutcome::Failure {
            established: true,
            stable: true,
            error: transient("Socket closed."),
        };
        let AfterAttempt::Backoff { state, delay_ms } =
            retry.finish(&attempt, lost, false, ONLINE, NOW, || 1.0)
        else {
            panic!("expected a back-off");
        };
        assert_eq!(delay_ms, 250);
        assert_eq!(state.attempt, 3);
        assert_eq!(plan(&mut retry, ONLINE, false).attempt, 2);
    }

    #[test]
    fn supervisor_restarts_the_ladder_when_a_resume_replaces_a_silent_socket() {
        let mut retry = RetryLoop::new();
        fail_once(&mut retry, transient("down"), 1.0);
        let attempt = plan(&mut retry, ONLINE, false);
        retry.connected(&attempt);
        let replaced = AttemptOutcome::Interrupted {
            established: true,
            stable: false,
            reset_retry: true,
        };
        assert_eq!(
            retry.finish(&attempt, replaced, false, OFFLINE, NOW, || 0.5),
            AfterAttempt::Continue
        );
        // The replacement tries at once, even while the network reports offline.
        let next = plan(&mut retry, OFFLINE, false);
        assert_eq!(next.attempt, 1);
        assert!(next.ignore_offline);
        // Only the pass right after it.
        retry.finish(
            &next,
            AttemptOutcome::Interrupted {
                established: false,
                stable: false,
                reset_retry: false,
            },
            false,
            OFFLINE,
            NOW,
            || 0.5,
        );
        assert!(matches!(retry.begin(OFFLINE, false), LoopStep::Offline(_)));
    }

    #[test]
    fn supervisor_reconnects_at_once_when_a_probe_went_unanswered() {
        let mut retry = RetryLoop::new();
        fail_once(&mut retry, transient("down"), 1.0);
        let attempt = plan(&mut retry, ONLINE, false);
        retry.connected(&attempt);
        let timed_out = AttemptOutcome::Failure {
            established: true,
            stable: false,
            error: ConnectionAttemptError::health_check_timeout("Mac mini"),
        };
        assert_eq!(
            retry.finish(&attempt, timed_out, true, ONLINE, NOW, || 0.5),
            AfterAttempt::Reconnect(connecting_state(
                ONLINE,
                1,
                1,
                None,
                ConnectionAttemptStage::Preparing
            ))
        );
        assert_eq!(plan(&mut retry, ONLINE, false).attempt, 1);
    }

    #[test]
    fn supervisor_stops_on_a_blocked_connection_until_a_signal() {
        let mut retry = RetryLoop::new();
        let attempt = plan(&mut retry, ONLINE, false);
        let blocked = ConnectionAttemptError::Blocked {
            reason: ConnectionBlockedReason::Authentication,
            detail: "Sign in again.".to_owned(),
        };
        let AfterAttempt::Blocked(state) = retry.finish(
            &attempt,
            failed(blocked.clone()),
            false,
            ONLINE,
            NOW,
            || 0.5,
        ) else {
            panic!("expected blocked");
        };
        assert_eq!(state.phase, SupervisorConnectionPhase::Blocked);
        assert_eq!(state.last_failure, Some(blocked.clone()));
        assert_eq!(state.retry_at, None);
        // Credentials changing is not an application activation; the blocked failure stays, and a
        // blocked attempt does not climb the ladder.
        let signal = SupervisorSignal::Wakeup(ConnectionWakeup::CredentialsChanged);
        retry.wait_ended(idle_wait_ends(&signal).unwrap());
        let next = plan(&mut retry, ONLINE, false);
        assert_eq!(next.attempt, 1);
        assert_eq!(next.last_failure, Some(blocked));
    }

    #[test]
    fn supervisor_restarted_loop_waits_out_the_ladder_ceiling() {
        let state = restarted_loop_state(ONLINE, 4, "Mac mini", NOW);
        assert_eq!(state.phase, SupervisorConnectionPhase::Backoff);
        assert_eq!(state.retry_at, Some(NOW + RETRY_MAX_DELAY_MS));
        assert_eq!(
            state.last_failure,
            Some(ConnectionAttemptError::unexpected("Mac mini"))
        );
        assert_eq!(
            restarted_loop_state(OFFLINE, 4, "Mac mini", NOW).phase,
            SupervisorConnectionPhase::Offline
        );
    }

    // Signals.

    fn watch(target: ConnectionTargetKind, uses_relay: bool) -> EstablishmentWatch {
        EstablishmentWatch {
            target,
            uses_relay,
            ignore_offline: false,
            device_offline: false,
        }
    }

    fn reset(reset_retry: bool) -> Option<EstablishmentInterrupt> {
        Some(EstablishmentInterrupt {
            reset_retry,
            relay_account_changed: false,
        })
    }

    #[test]
    fn supervisor_does_not_let_the_initial_connect_signal_or_wakeups_cancel_an_attempt() {
        let mut attempt = watch(ConnectionTargetKind::Bearer, false);
        for signal in [
            SupervisorSignal::ConnectRequested,
            SupervisorSignal::BetterRouteAvailable {
                route_id: "lan".to_owned(),
            },
            SupervisorSignal::Wakeup(ConnectionWakeup::ApplicationActive),
            SupervisorSignal::Wakeup(ConnectionWakeup::NetworkChanged),
            SupervisorSignal::Wakeup(ConnectionWakeup::CredentialsChanged),
            SupervisorSignal::NetworkChanged(NetworkStatus::Online),
        ] {
            assert_eq!(attempt.read(&signal, false), None, "{signal:?}");
        }
        assert_eq!(
            attempt.read(&SupervisorSignal::DisconnectRequested, false),
            reset(false)
        );
        // A retry interrupts only once the loop has taken its flag.
        assert_eq!(attempt.read(&SupervisorSignal::RetryRequested, false), None);
        assert_eq!(
            attempt.read(&SupervisorSignal::RetryRequested, true),
            reset(false)
        );
        // An attempt that ran into a long suspension is likely stuck.
        assert_eq!(
            attempt.read(
                &SupervisorSignal::Wakeup(ConnectionWakeup::ApplicationActiveLong),
                false
            ),
            reset(true)
        );
        assert_eq!(
            attempt.read(
                &SupervisorSignal::NetworkChanged(NetworkStatus::Offline),
                false
            ),
            reset(false)
        );
        let mut ignoring = EstablishmentWatch {
            ignore_offline: true,
            ..watch(ConnectionTargetKind::Bearer, false)
        };
        assert_eq!(
            ignoring.read(
                &SupervisorSignal::NetworkChanged(NetworkStatus::Offline),
                false
            ),
            None
        );
    }

    #[test]
    fn supervisor_keeps_a_primary_attempt_through_an_offline_report_and_restarts_it_after() {
        let mut primary = watch(ConnectionTargetKind::Primary, false);
        assert_eq!(
            primary.read(
                &SupervisorSignal::NetworkChanged(NetworkStatus::Offline),
                false
            ),
            None
        );
        assert_eq!(
            primary.read(
                &SupervisorSignal::NetworkChanged(NetworkStatus::Online),
                false
            ),
            reset(true)
        );
        let mut online = watch(ConnectionTargetKind::Primary, false);
        assert_eq!(
            online.read(
                &SupervisorSignal::NetworkChanged(NetworkStatus::Online),
                false
            ),
            None
        );
    }

    #[test]
    fn supervisor_restarts_a_relay_attempt_when_the_managed_account_changes() {
        let mut relay = watch(ConnectionTargetKind::Bearer, true);
        assert_eq!(
            relay.read(
                &SupervisorSignal::Wakeup(ConnectionWakeup::CredentialsChanged),
                false
            ),
            Some(EstablishmentInterrupt {
                reset_retry: false,
                relay_account_changed: true,
            })
        );
    }

    #[test]
    fn supervisor_ends_a_live_session_only_on_disconnect_a_better_route_or_a_relay_account_change()
    {
        let credentials = SupervisorSignal::Wakeup(ConnectionWakeup::CredentialsChanged);
        assert_eq!(connected_lease_end(&credentials, false), None);
        assert_eq!(
            connected_lease_end(&credentials, true),
            Some(LeaseEnd::RelayAccountChanged)
        );
        // An explicit disconnect is never lost among other signals.
        assert_eq!(
            connected_lease_end(&SupervisorSignal::DisconnectRequested, true),
            Some(LeaseEnd::Disconnected)
        );
        let better = connected_lease_end(
            &SupervisorSignal::BetterRouteAvailable {
                route_id: "lan".to_owned(),
            },
            false,
        )
        .unwrap();
        assert!(better.resets_retry());
        assert!(!LeaseEnd::Disconnected.resets_retry());
        for signal in [
            SupervisorSignal::ConnectRequested,
            SupervisorSignal::RetryRequested,
            SupervisorSignal::NetworkChanged(NetworkStatus::Offline),
            SupervisorSignal::Wakeup(ConnectionWakeup::ApplicationActiveLong),
        ] {
            assert_eq!(connected_lease_end(&signal, true), None, "{signal:?}");
        }
    }

    #[test]
    fn supervisor_probes_with_the_deadline_each_signal_and_route_allows() {
        use ConnectionRouteKind as R;
        use ConnectionWakeup as W;
        use SupervisorSignal as S;
        let cases: [(S, Option<R>, Option<u64>); 16] = [
            (S::RetryRequested, Some(R::Relay), Some(3_000)),
            (
                S::NetworkChanged(NetworkStatus::Offline),
                Some(R::Relay),
                Some(3_000),
            ),
            (
                S::NetworkChanged(NetworkStatus::Online),
                Some(R::Relay),
                None,
            ),
            // A loopback socket does not depend on the device's physical network.
            (
                S::NetworkChanged(NetworkStatus::Offline),
                Some(R::Loopback),
                None,
            ),
            (S::Wakeup(W::NetworkChanged), Some(R::Loopback), None),
            (S::Wakeup(W::NetworkChanged), Some(R::Lan), Some(3_000)),
            (S::Wakeup(W::NetworkChanged), Some(R::Tailnet), Some(15_000)),
            (
                S::Wakeup(W::ApplicationActiveProbe),
                Some(R::Loopback),
                Some(3_000),
            ),
            (S::Wakeup(W::ApplicationActiveProbe), None, Some(15_000)),
            (S::Wakeup(W::ApplicationActive), Some(R::Lan), Some(15_000)),
            (
                S::Wakeup(W::ApplicationActiveLong),
                Some(R::Relay),
                Some(1_500),
            ),
            (S::Wakeup(W::CredentialsChanged), Some(R::Relay), None),
            (S::Wakeup(W::ApplicationFocused), Some(R::Relay), None),
            (S::ConnectRequested, Some(R::Relay), None),
            (S::DisconnectRequested, Some(R::Relay), None),
            (
                S::BetterRouteAvailable {
                    route_id: "lan".to_owned(),
                },
                Some(R::Relay),
                None,
            ),
        ];
        for (signal, route, expected) in cases {
            assert_eq!(
                probe_timeout_ms(&signal, route),
                expected,
                "{signal:?} {route:?}"
            );
        }
        assert!(is_foreground_probe(&S::Wakeup(W::ApplicationActive)));
        assert!(!is_foreground_probe(&S::Wakeup(W::ApplicationActiveProbe)));
        assert!(is_long_resume(&S::Wakeup(W::ApplicationActiveLong)));
        assert!(requests_better_route_check(&S::NetworkChanged(
            NetworkStatus::Online
        )));
        assert!(!requests_better_route_check(&S::NetworkChanged(
            NetworkStatus::Offline
        )));
        assert!(requests_better_route_check(&S::Wakeup(
            W::ApplicationActive
        )));
        assert!(!requests_better_route_check(&S::Wakeup(
            W::CredentialsChanged
        )));
    }

    #[test]
    fn supervisor_replaces_a_remote_socket_only_after_two_and_a_half_seconds_of_silence() {
        assert_eq!(
            remaining_silence_ms(Some(ConnectionRouteKind::Relay), false, 600),
            1_900
        );
        assert_eq!(
            remaining_silence_ms(Some(ConnectionRouteKind::Relay), false, 4_000),
            0
        );
        // Without the wait after a long resume, or on a route that answers quickly.
        assert_eq!(
            remaining_silence_ms(Some(ConnectionRouteKind::Relay), true, 600),
            0
        );
        assert_eq!(
            remaining_silence_ms(Some(ConnectionRouteKind::Lan), false, 600),
            0
        );
    }

    #[test]
    fn supervisor_ends_waits_on_the_signals_typescript_does() {
        use ConnectionWakeup as W;
        use SupervisorSignal as S;
        let better = S::BetterRouteAvailable {
            route_id: "lan".to_owned(),
        };
        assert_eq!(retry_wait_ends(&better), None);
        assert_eq!(idle_wait_ends(&better), None);
        for signal in [
            S::ConnectRequested,
            S::DisconnectRequested,
            S::RetryRequested,
            S::NetworkChanged(NetworkStatus::Online),
            S::Wakeup(W::CredentialsChanged),
        ] {
            assert_eq!(retry_wait_ends(&signal), Some(false), "{signal:?}");
            assert_eq!(idle_wait_ends(&signal), Some(false), "{signal:?}");
        }
        for wakeup in [
            W::ApplicationActive,
            W::ApplicationActiveProbe,
            W::ApplicationActiveLong,
            W::NetworkChanged,
        ] {
            assert_eq!(
                retry_wait_ends(&S::Wakeup(wakeup)),
                Some(true),
                "{wakeup:?}"
            );
            assert_eq!(idle_wait_ends(&S::Wakeup(wakeup)), Some(true), "{wakeup:?}");
        }
    }
}
