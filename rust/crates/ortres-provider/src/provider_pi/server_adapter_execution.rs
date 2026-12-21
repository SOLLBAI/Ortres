#![allow(dead_code)]

//! Port of the remaining `makePiAdapterV2` execution wiring in
//! `packages/provider-pi/src/server/adapter.ts`: `rollbackThread`
//! (lines 3965–4113, barrier acquire/use/release + fork + ownership
//! revalidation), `interruptTurn` (lines 3754–3816), and
//! `respondToRuntimeRequest` (lines 3817–~3960). Slice 18 of #1432 (C8),
//! completing Pi. Connection spawn, scope/finalizers, registration
//! execution, and the session-event pump remain injected driver slices
//! (orchestration ports). Decision helpers from slices 10/12/16 are reused.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::server_adapter_discovery_fork::PiForkTurn;
use crate::server_adapter_discovery_fork::{
    PiForkBoundary, PiSessionListing, pi_fork_boundary, pi_fork_entry, pi_turn_entry_id,
};
use crate::server_rpc::{pi_record_field, pi_record_string};

/// Protocol-error detail strings (verbatim from adapter.ts).
pub const ERR_ROLLBACK_DURING_REGISTRATION: &str =
    "Cannot roll back a Pi thread during registration";
pub const ERR_NO_REGISTERED_THREAD: &str = "Pi session has no registered thread";
pub const ERR_ROLLBACK_WRONG_THREAD: &str =
    "Pi rollback requested for a thread this session does not host";
pub const ERR_ROLLBACK_ACTIVE_TURN: &str = "Cannot roll back while a Pi turn is active";
pub const ERR_ROLLBACK_PENDING_WAKE: &str = "Cannot roll back while native Pi work awaits a turn";
pub const ERR_FORK_CANCELLED: &str = "A Pi extension cancelled the session fork";
pub const ERR_FORK_NO_FILE: &str = "Pi fork did not return a persisted session file";
pub const ERR_TRANSPORT_CLOSED_ROLLBACK: &str = "Pi transport closed during rollback";
pub const ERR_NATIVE_WORK_DURING_ROLLBACK: &str =
    "Native Pi work started while rollback was changing the session";
pub const ERR_ROLLBACK_OWNERSHIP_BEFORE: &str =
    "Pi rollback ownership changed before its fork could start";
pub const ERR_ROLLBACK_OWNERSHIP_DURING: &str = "Pi rollback ownership changed during its fork";
pub const ERR_SESSION_CLOSED_ROLLBACK: &str = "Pi session closed during rollback";
pub const ERR_TRANSPORT_CLOSED_DURING_ROLLBACK: &str = "Pi transport closed during rollback";
/// `Pi turn {id} is not active` (line 3763) template.
pub fn err_turn_not_active(provider_turn_id: &str) -> String {
    format!("Pi turn {provider_turn_id} is not active")
}

/// `ProviderAdapterProtocolError` application detail (verbatim messages above).
#[derive(Debug, Clone, PartialEq)]
pub struct PiProtocolError {
    pub detail: String,
}

impl std::fmt::Display for PiProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for PiProtocolError {}

fn protocol_error(detail: impl Into<String>) -> PiProtocolError {
    PiProtocolError {
        detail: detail.into(),
    }
}

/// Rollback input state read by the guards (lines 3967–4009).
#[derive(Debug, Clone, PartialEq)]
pub struct PiRollbackState {
    pub registration_in_progress: bool,
    pub has_thread_state: bool,
    pub hosted_thread_id: Option<String>,
    pub active_turn_present: bool,
    pub pending_wake_present: bool,
    pub closed: bool,
    pub stop_requested: bool,
    pub barrier_active: bool,
}

/// `rollbackThread` guard decision (lines 3967–3999).
#[derive(Debug, Clone, PartialEq)]
pub enum RollbackGuard {
    /// Fresh runtime must load the persisted session first (`registerThread`).
    RegisterFirst,
    Error(PiProtocolError),
    Proceed,
}

/// Evaluate the rollback preconditions (lines 3967–3999).
pub fn rollback_guard(
    state: &PiRollbackState,
    rollback_thread_id: &str,
    has_native_thread_ref: bool,
) -> RollbackGuard {
    if state.registration_in_progress {
        return RollbackGuard::Error(protocol_error(ERR_ROLLBACK_DURING_REGISTRATION));
    }
    if !state.has_thread_state && has_native_thread_ref {
        return RollbackGuard::RegisterFirst;
    }
    if !state.has_thread_state {
        return RollbackGuard::Error(protocol_error(ERR_NO_REGISTERED_THREAD));
    }
    if state.hosted_thread_id.as_deref() != Some(rollback_thread_id) {
        return RollbackGuard::Error(protocol_error(ERR_ROLLBACK_WRONG_THREAD));
    }
    if state.active_turn_present {
        return RollbackGuard::Error(protocol_error(ERR_ROLLBACK_ACTIVE_TURN));
    }
    if state.pending_wake_present {
        return RollbackGuard::Error(protocol_error(ERR_ROLLBACK_PENDING_WAKE));
    }
    RollbackGuard::Proceed
}

/// `rollbackThread` barrier revalidation before the fork (lines 4012–4023).
pub fn rollback_barrier_acquirable(
    state: &PiRollbackState,
    thread_unchanged: bool,
) -> Result<(), PiProtocolError> {
    if state.barrier_active
        || state.registration_in_progress
        || !thread_unchanged
        || state.active_turn_present
        || state.pending_wake_present
        || state.closed
        || state.stop_requested
    {
        return Err(protocol_error(ERR_ROLLBACK_OWNERSHIP_BEFORE));
    }
    Ok(())
}

/// `rollbackThread` post-barrier revalidation (lines 4068–4076).
pub fn rollback_still_owned(
    state: &PiRollbackState,
    thread_unchanged: bool,
) -> Result<(), PiProtocolError> {
    if !thread_unchanged || state.active_turn_present || state.closed || state.stop_requested {
        return Err(protocol_error(ERR_ROLLBACK_OWNERSHIP_DURING));
    }
    Ok(())
}

/// Fork-request slice (`lifecycleRequest({type: "fork"})`).
pub type ForkRequestFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// Entries-request slice (`request({type: "get_entries"})`).
pub type GetEntriesFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Option<Value>, String>> + Send>> + Send + Sync,
>;

/// State-request slice (`request({type: "get_state"})`).
pub type GetStateFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// Barrier event enqueue slice (`Queue.offer(connection.events, ...)`).
pub type EnqueueBarrierFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// New-thread snapshot slice (`piThreadSnapshot`): builds the returned
/// provider-thread snapshot JSON for the forked session file/leaf.
pub type PiThreadSnapshotFn = Arc<dyn Fn(Option<&str>, Option<&str>) -> Value + Send + Sync>;

/// Thread-update slice (`updateProviderThread` with fork refs).
pub type UpdateThreadForkFn = Arc<
    dyn Fn(Option<String>, Option<String>) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Terminate slice (`connection.terminate` on interrupt of the fork effect).
pub type TerminateFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Stop-pending-wake slice (`stopPendingWake`).
pub type StopWakeFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Rollback execution dependencies (lines 4009–4091).
pub struct RollbackExecutionDeps {
    pub fork_request: ForkRequestFn,
    pub get_state: GetStateFn,
    pub get_entries: GetEntriesFn,
    pub enqueue_barrier: EnqueueBarrierFn,
    pub await_barrier: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
    pub snapshot: PiThreadSnapshotFn,
    pub update_thread: UpdateThreadForkFn,
    pub terminate: TerminateFn,
    pub stop_pending_wake: StopWakeFn,
    pub pending_wake_present: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Execution outcome of one rollback (lines 4009–4091).
#[derive(Debug, Clone, PartialEq)]
pub enum RollbackOutcome {
    /// `boundary.type === "nothing"`: unchanged snapshot.
    Unchanged,
    /// Fork completed: new session file + leaf.
    Forked {
        session_file: String,
        leaf_id: Option<String>,
    },
    Error(PiProtocolError),
}

/// `rollbackThread` execution core (lines 4004–4091) minus barrier
/// acquire/release framing (the caller owns the permit + barrier cell).
pub async fn execute_rollback_fork(
    deps: &RollbackExecutionDeps,
    boundary: &PiForkBoundary,
    listing: Option<&PiSessionListing>,
    provider_thread_created_epoch_ms: i64,
    invalidate_thread_state: &Arc<dyn Fn() + Send + Sync>,
) -> RollbackOutcome {
    let entry_id = match pi_fork_entry(boundary, listing, provider_thread_created_epoch_ms) {
        Ok(id) => id,
        Err(detail) => return RollbackOutcome::Error(protocol_error(detail)),
    };
    let fork_data = match (deps.fork_request)(json!({"type": "fork", "entryId": entry_id})).await {
        Ok(data) => data,
        Err(cause) => return RollbackOutcome::Error(protocol_error(cause)),
    };
    if pi_record_field(&fork_data, "cancelled") == Some(&Value::Bool(true)) {
        return RollbackOutcome::Error(protocol_error(ERR_FORK_CANCELLED));
    }
    let fork_state = match (deps.get_state)().await {
        Ok(state) => state,
        Err(cause) => {
            invalidate_thread_state();
            return RollbackOutcome::Error(protocol_error(cause));
        }
    };
    let Some(fork_session_file) = pi_record_string(&fork_state, "sessionFile").map(str::to_string)
    else {
        invalidate_thread_state();
        return RollbackOutcome::Error(protocol_error(ERR_FORK_NO_FILE));
    };
    let entries_data = (deps.get_entries)().await.ok().flatten();
    let leaf_id = entries_data
        .as_ref()
        .and_then(|data| pi_record_string(data, "leafId"))
        .map(str::to_string);
    // RPC responses bypass the pump; drain prior native events before replacing their binding.
    let queued = (deps.enqueue_barrier)(json!({
        "type": "t3.rollback_barrier",
        "barrier": "rollback",
    }))
    .await;
    if !queued {
        return RollbackOutcome::Error(protocol_error(ERR_TRANSPORT_CLOSED_ROLLBACK));
    }
    (deps.await_barrier)().await;
    if (deps.pending_wake_present)() {
        (deps.stop_pending_wake)().await;
        return RollbackOutcome::Error(protocol_error(ERR_NATIVE_WORK_DURING_ROLLBACK));
    }
    RollbackOutcome::Forked {
        session_file: fork_session_file,
        leaf_id,
    }
}

/// `interruptTurn` decision (lines 3754–3803).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptPlan {
    /// No active turn + restart requested: stop the pending wake only.
    StopPendingWakeOnly,
    /// No matching active turn: protocol error (verbatim detail).
    NotActive { detail: String },
    /// Terminate path (restart/settle/compaction): capture refs, then terminate.
    Terminate {
        clear_queue_first: bool,
        abort_first: bool,
    },
    /// Plain abort path: clear queue, then abort (failure un-interrupts).
    Abort,
}

/// Plan an interrupt (lines 3754–3803).
#[allow(clippy::too_many_arguments)]
pub fn plan_interrupt(
    has_active_turn: bool,
    turn_id_matches: bool,
    provider_turn_id: &str,
    request_runtime_restart: bool,
    settle_when_idle: bool,
    active_compaction: bool,
    manual_compact_in_flight: bool,
    native_compacting: bool,
) -> InterruptPlan {
    if !has_active_turn && request_runtime_restart {
        return InterruptPlan::StopPendingWakeOnly;
    }
    if !has_active_turn || !turn_id_matches {
        return InterruptPlan::NotActive {
            detail: err_turn_not_active(provider_turn_id),
        };
    }
    if request_runtime_restart
        || settle_when_idle
        || active_compaction
        || manual_compact_in_flight
        || native_compacting
    {
        return InterruptPlan::Terminate {
            clear_queue_first: request_runtime_restart && !settle_when_idle,
            abort_first: request_runtime_restart && !settle_when_idle,
        };
    }
    InterruptPlan::Abort
}

/// `respondToRuntimeRequest` decision (lines 3817–3857) as data: expiry,
/// custom-answer routing, and session-approval recording.
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeResponsePlan {
    /// No pending prompt with this id.
    NotFound { detail: String },
    /// Prompt expired (cancel + protocol error).
    Expired { detail: String },
    /// Answer normally; `value` is the extension-ui response payload.
    Answer {
        value: Value,
        record_session_approval: bool,
    },
    /// Custom-answer follow-up: queue the raw value, reply with the sentinel.
    QueueFollowUp { value: String, sentinel: String },
}

/// Plan a runtime-request response (lines 3817–3859). `expires_at`/`now_ms`
/// are epoch milliseconds; `pending_found`/`custom_route` describe the prompt.
#[allow(clippy::too_many_arguments)]
pub fn plan_runtime_response(
    request_id: &str,
    pending_found: bool,
    expires_at: Option<i64>,
    now_ms: i64,
    method: &str,
    answered_value: Option<&str>,
    route_lines: Option<&[String]>,
    route_sentinel: Option<&str>,
    decision: Option<&str>,
) -> RuntimeResponsePlan {
    if !pending_found {
        return RuntimeResponsePlan::NotFound {
            detail: format!("No pending Pi extension request {request_id}"),
        };
    }
    if expires_at.is_some_and(|expiry| now_ms >= expiry) {
        return RuntimeResponsePlan::Expired {
            detail: format!("Pi extension request {request_id} has expired"),
        };
    }
    if let (Some(value), Some(lines), Some(sentinel)) =
        (answered_value, route_lines, route_sentinel)
        && !value.trim().is_empty()
        && !lines.iter().any(|line| line == value)
    {
        return RuntimeResponsePlan::QueueFollowUp {
            value: value.to_string(),
            sentinel: sentinel.to_string(),
        };
    }
    let value = match method {
        "confirm" => match decision {
            Some("accept") | Some("acceptForSession") => json!({"confirmed": true}),
            Some("decline") => json!({"confirmed": false}),
            _ => json!({"cancelled": true}),
        },
        _ => match answered_value {
            Some(text) => json!({"value": text}),
            None => json!({"cancelled": true}),
        },
    };
    RuntimeResponsePlan::Answer {
        record_session_approval: method == "confirm" && decision == Some("acceptForSession"),
        value,
    }
}

/// Custom-answer follow-up queue append (lines 3844–3847).
pub fn queue_follow_up(follow_ups: &mut HashMap<String, Vec<String>>, prefix: &str, value: &str) {
    follow_ups
        .entry(prefix.to_string())
        .or_default()
        .push(value.to_string());
}

/// Session-spawn decision (`openSession`, lines 507–545): resume the
/// persisted session file when threads exist, else a fresh session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionSpawnPlan {
    Resume { session_path: String },
    Fresh,
}

/// Session-spawn planning (lines 507–558): header-cwd agreement decides
/// whether the initial (persisted) path may be resumed.
pub fn plan_session_spawn(
    initial_path: Option<&str>,
    header_names_cwd: bool,
    existing_native_thread_id: Option<&str>,
) -> SessionSpawnPlan {
    if let Some(path) = initial_path.filter(|path| !path.is_empty())
        && header_names_cwd
    {
        return SessionSpawnPlan::Resume {
            session_path: path.to_string(),
        };
    }
    if let Some(native) = existing_native_thread_id.filter(|path| !path.is_empty()) {
        return SessionSpawnPlan::Resume {
            session_path: native.to_string(),
        };
    }
    SessionSpawnPlan::Fresh
}

/// Rollback barrier release (lines 4092–4095): clear only our own barrier.
pub fn release_rollback_barrier(active: &mut Option<String>, ours: &str) -> bool {
    if active.as_deref() == Some(ours) {
        *active = None;
        true
    } else {
        false
    }
}

/// Rollback entry resolution helper (slice 10 reuse): thin re-export for
/// callers that only need the boundary → entry-id result.
pub fn rollback_fork_entry_id(
    boundary: &PiForkBoundary,
    listing: Option<&PiSessionListing>,
    created_epoch_ms: i64,
) -> Result<String, String> {
    pi_fork_entry(boundary, listing, created_epoch_ms)
}

/// Boundary construction helper (slice 10 reuse).
pub fn rollback_boundary(
    target: Option<&PiForkTurn>,
    turns: &[PiForkTurn],
    session_file: Option<&str>,
) -> PiForkBoundary {
    pi_fork_boundary(target, turns, session_file)
}

/// Turn-entry id helper (slice 10 reuse).
pub fn rollback_turn_entry_id(turn: Option<&PiForkTurn>) -> Option<String> {
    pi_turn_entry_id(turn)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> PiRollbackState {
        PiRollbackState {
            registration_in_progress: false,
            has_thread_state: true,
            hosted_thread_id: Some("thread-1".to_string()),
            active_turn_present: false,
            pending_wake_present: false,
            closed: false,
            stop_requested: false,
            barrier_active: false,
        }
    }

    // TS: rollback guards (lines 3967-3999).
    #[test]
    fn rollback_guard_matrix() {
        let base = state();
        assert_eq!(
            rollback_guard(&base, "thread-1", true),
            RollbackGuard::Proceed
        );
        let registering = PiRollbackState {
            registration_in_progress: true,
            ..base.clone()
        };
        assert_eq!(
            rollback_guard(&registering, "thread-1", true),
            RollbackGuard::Error(PiProtocolError {
                detail: ERR_ROLLBACK_DURING_REGISTRATION.to_string()
            })
        );
        let fresh = PiRollbackState {
            has_thread_state: false,
            ..base.clone()
        };
        assert_eq!(
            rollback_guard(&fresh, "thread-1", true),
            RollbackGuard::RegisterFirst
        );
        assert_eq!(
            rollback_guard(&fresh, "thread-1", false),
            RollbackGuard::Error(PiProtocolError {
                detail: ERR_NO_REGISTERED_THREAD.to_string()
            })
        );
        assert_eq!(
            rollback_guard(&base, "other", true),
            RollbackGuard::Error(PiProtocolError {
                detail: ERR_ROLLBACK_WRONG_THREAD.to_string()
            })
        );
        let busy = PiRollbackState {
            active_turn_present: true,
            ..base.clone()
        };
        assert!(matches!(
            rollback_guard(&busy, "thread-1", true),
            RollbackGuard::Error(_)
        ));
        let waking = PiRollbackState {
            pending_wake_present: true,
            ..base
        };
        assert!(matches!(
            rollback_guard(&waking, "thread-1", true),
            RollbackGuard::Error(_)
        ));
    }

    // TS: barrier acquire/revalidate/release (lines 4012-4095).
    #[test]
    fn barrier_lifecycle() {
        let base = state();
        assert!(rollback_barrier_acquirable(&base, true).is_ok());
        assert!(rollback_barrier_acquirable(&base, false).is_err());
        let occupied = PiRollbackState {
            barrier_active: true,
            ..base.clone()
        };
        assert!(rollback_barrier_acquirable(&occupied, true).is_err());
        assert!(rollback_still_owned(&base, true).is_ok());
        let mut active: Option<String> = Some("ours".to_string());
        assert!(release_rollback_barrier(&mut active, "ours"));
        assert!(active.is_none());
        let mut active: Option<String> = Some("theirs".to_string());
        assert!(!release_rollback_barrier(&mut active, "ours"));
        assert_eq!(active.as_deref(), Some("theirs"));
    }

    fn boundary_entry() -> PiForkBoundary {
        PiForkBoundary::Entry {
            entry_id: "e2".to_string(),
            turn: PiForkTurn {
                ordinal: 2,
                native_turn_ref: Some(json!({"strength": "strong", "nativeId": "e2"})),
                native_thread_ref: None,
                started_at: Some("2026-01-01T00:00:00Z".to_string()),
                completed_at: Some("2026-01-01T00:01:00Z".to_string()),
            },
            target: None,
        }
    }

    fn deps(
        fork_data: Value,
        state_data: Option<Value>,
        barrier_ok: bool,
        pending_wake: bool,
    ) -> RollbackExecutionDeps {
        let state_capture = state_data.clone();
        RollbackExecutionDeps {
            fork_request: Arc::new(move |_record| {
                let data = fork_data.clone();
                Box::pin(async move { Ok(data) })
            }),
            get_state: Arc::new(move || {
                let state = state_capture.clone();
                Box::pin(async move {
                    match state {
                        Some(data) => Ok(data),
                        None => Err("boom".to_string()),
                    }
                })
            }),
            get_entries: Arc::new(|| {
                Box::pin(async { Ok(Some(json!({"leafId": "leaf-1", "entries": []}))) })
            }),
            enqueue_barrier: Arc::new(move |_event| Box::pin(async move { barrier_ok })),
            await_barrier: Arc::new(|| Box::pin(async {})),
            snapshot: Arc::new(|file, leaf| json!({"file": file, "leaf": leaf})),
            update_thread: Arc::new(|_file, _leaf| Box::pin(async {})),
            terminate: Arc::new(|| Box::pin(async {})),
            stop_pending_wake: Arc::new(|| Box::pin(async {})),
            pending_wake_present: Arc::new(move || pending_wake),
        }
    }

    // TS: fork execution happy path (lines 4034-4091).
    #[tokio::test]
    async fn fork_execution_happy_path() {
        let deps = deps(
            json!({}),
            Some(json!({"sessionFile": "/new.jsonl"})),
            true,
            false,
        );
        let invalidate: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        match execute_rollback_fork(&deps, &boundary_entry(), None, 0, &invalidate).await {
            RollbackOutcome::Forked {
                session_file,
                leaf_id,
            } => {
                assert_eq!(session_file, "/new.jsonl");
                assert_eq!(leaf_id.as_deref(), Some("leaf-1"));
            }
            other => panic!("expected forked, got {other:?}"),
        }
    }

    // TS: fork cancellation + missing session file + closed transport + wake.
    #[tokio::test]
    async fn fork_execution_failures() {
        let invalidate: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let cancelled = deps(
            json!({"cancelled": true}),
            Some(json!({"sessionFile": "/x"})),
            true,
            false,
        );
        assert_eq!(
            execute_rollback_fork(&cancelled, &boundary_entry(), None, 0, &invalidate).await,
            RollbackOutcome::Error(PiProtocolError {
                detail: ERR_FORK_CANCELLED.to_string()
            })
        );
        let no_file = deps(json!({}), Some(json!({})), true, false);
        assert_eq!(
            execute_rollback_fork(&no_file, &boundary_entry(), None, 0, &invalidate).await,
            RollbackOutcome::Error(PiProtocolError {
                detail: ERR_FORK_NO_FILE.to_string()
            })
        );
        let closed_transport = deps(json!({}), Some(json!({"sessionFile": "/x"})), false, false);
        assert_eq!(
            execute_rollback_fork(&closed_transport, &boundary_entry(), None, 0, &invalidate).await,
            RollbackOutcome::Error(PiProtocolError {
                detail: ERR_TRANSPORT_CLOSED_ROLLBACK.to_string()
            })
        );
        let waking = deps(json!({}), Some(json!({"sessionFile": "/x"})), true, true);
        assert_eq!(
            execute_rollback_fork(&waking, &boundary_entry(), None, 0, &invalidate).await,
            RollbackOutcome::Error(PiProtocolError {
                detail: ERR_NATIVE_WORK_DURING_ROLLBACK.to_string()
            })
        );
    }

    // TS: interrupt planning (lines 3754-3803).
    #[test]
    fn interrupt_plans() {
        assert_eq!(
            plan_interrupt(false, false, "t1", true, false, false, false, false),
            InterruptPlan::StopPendingWakeOnly
        );
        assert_eq!(
            plan_interrupt(false, false, "t1", false, false, false, false, false),
            InterruptPlan::NotActive {
                detail: "Pi turn t1 is not active".to_string()
            }
        );
        assert_eq!(
            plan_interrupt(true, false, "t1", false, false, false, false, false),
            InterruptPlan::NotActive {
                detail: "Pi turn t1 is not active".to_string()
            }
        );
        assert_eq!(
            plan_interrupt(true, true, "t1", false, false, true, false, false),
            InterruptPlan::Terminate {
                clear_queue_first: false,
                abort_first: false
            }
        );
        assert_eq!(
            plan_interrupt(true, true, "t1", true, false, false, false, false),
            InterruptPlan::Terminate {
                clear_queue_first: true,
                abort_first: true
            }
        );
        assert_eq!(
            plan_interrupt(true, true, "t1", false, false, false, false, false),
            InterruptPlan::Abort
        );
    }

    // TS: respondToRuntimeRequest planning (lines 3817-3859).
    #[test]
    fn runtime_response_plans() {
        assert_eq!(
            plan_runtime_response(
                "r1",
                false,
                None,
                0,
                "confirm",
                None,
                None,
                None,
                Some("accept")
            ),
            RuntimeResponsePlan::NotFound {
                detail: "No pending Pi extension request r1".to_string()
            }
        );
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                Some(100),
                150,
                "confirm",
                None,
                None,
                None,
                Some("accept")
            ),
            RuntimeResponsePlan::Expired {
                detail: "Pi extension request r1 has expired".to_string()
            }
        );
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                None,
                0,
                "confirm",
                None,
                None,
                None,
                Some("acceptForSession")
            ),
            RuntimeResponsePlan::Answer {
                value: json!({"confirmed": true}),
                record_session_approval: true
            }
        );
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                None,
                0,
                "confirm",
                None,
                None,
                None,
                Some("decline")
            ),
            RuntimeResponsePlan::Answer {
                value: json!({"confirmed": false}),
                record_session_approval: false
            }
        );
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                None,
                0,
                "input",
                Some("typed"),
                None,
                None,
                None
            ),
            RuntimeResponsePlan::Answer {
                value: json!({"value": "typed"}),
                record_session_approval: false
            }
        );
        let lines = vec!["1. a — alpha".to_string(), "Type something.".to_string()];
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                None,
                0,
                "input",
                Some("Other (type)"),
                Some(&lines),
                Some("Type something."),
                None
            ),
            RuntimeResponsePlan::QueueFollowUp {
                value: "Other (type)".to_string(),
                sentinel: "Type something.".to_string()
            }
        );
        assert_eq!(
            plan_runtime_response(
                "r1",
                true,
                None,
                0,
                "input",
                Some("1. a — alpha"),
                Some(&lines),
                Some("Type something."),
                None
            ),
            RuntimeResponsePlan::Answer {
                value: json!({"value": "1. a — alpha"}),
                record_session_approval: false
            }
        );
    }

    // TS: follow-up queue append + session spawn planning.
    #[test]
    fn follow_up_and_spawn_planning() {
        let mut follow_ups: HashMap<String, Vec<String>> = HashMap::new();
        queue_follow_up(&mut follow_ups, "[Q] Pick", "typed one");
        queue_follow_up(&mut follow_ups, "[Q] Pick", "typed two");
        assert_eq!(follow_ups["[Q] Pick"], ["typed one", "typed two"]);
        assert_eq!(
            plan_session_spawn(Some("/s.jsonl"), true, None),
            SessionSpawnPlan::Resume {
                session_path: "/s.jsonl".to_string()
            }
        );
        assert_eq!(
            plan_session_spawn(Some("/s.jsonl"), false, Some("/other.jsonl")),
            SessionSpawnPlan::Resume {
                session_path: "/other.jsonl".to_string()
            }
        );
        assert_eq!(
            plan_session_spawn(None, true, None),
            SessionSpawnPlan::Fresh
        );
    }
}
