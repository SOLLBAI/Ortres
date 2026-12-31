#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/project/WorktreeSetupTracker.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::Stream;
use ortres_shared::assistant_citations::splits_surrogate_pair;
use ortres_store::payload_scalars::format_iso_millis;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const TAIL_LINE_LIMIT: usize = 4;
const FINISHED_RETENTION: Duration = Duration::from_secs(30);

/// `WORKTREE_SETUP_DETAIL_MAX_LENGTH`.
const WORKTREE_SETUP_DETAIL_MAX_LENGTH: usize = 200;
/// `WORKTREE_SETUP_TAIL_LINE_MAX_LENGTH`.
const WORKTREE_SETUP_TAIL_LINE_MAX_LENGTH: usize = 400;
/// `WORKTREE_SETUP_ERROR_MAX_LENGTH`.
const WORKTREE_SETUP_ERROR_MAX_LENGTH: usize = 1000;
/// `WORKTREE_SETUP_STAGE_ORDER`.
const WORKTREE_SETUP_STAGE_ORDER: [WorktreeSetupStageId; 5] = [
    WorktreeSetupStageId::Fetch,
    WorktreeSetupStageId::Checkout,
    WorktreeSetupStageId::Submodules,
    WorktreeSetupStageId::SetupScript,
    WorktreeSetupStageId::Agent,
];

/// `WorktreeSetupStageId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeSetupStageId {
    Fetch,
    Checkout,
    Submodules,
    SetupScript,
    Agent,
}

/// `WorktreeSetupStageStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeSetupStageStatus {
    Pending,
    Running,
    Done,
    Skipped,
    Warning,
    Failed,
}

/// `WorktreeSetupPhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeSetupPhase {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// `WorktreeSetupStage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSetupStage {
    pub id: WorktreeSetupStageId,
    pub status: WorktreeSetupStageStatus,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub percent: Option<i64>,
    pub detail: Option<String>,
    pub tail: Vec<String>,
}

/// `WorktreeSetupSnapshot["setupScript"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSetupSnapshotSetupScript {
    pub name: String,
    pub command: String,
    pub terminal_id: String,
}

/// `WorktreeSetupSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSetupSnapshot {
    pub thread_id: String,
    pub phase: WorktreeSetupPhase,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub branch: Option<String>,
    pub base_ref: Option<String>,
    pub worktree_path: Option<String>,
    pub setup_script: Option<WorktreeSetupSnapshotSetupScript>,
    pub stages: Vec<WorktreeSetupStage>,
    pub error: Option<String>,
    pub sequence: u64,
}

/// `Fiber.Fiber<unknown, unknown>`: only `Fiber.interrupt` is used by the tracker.
pub trait SetupFiber: Send + Sync {
    fn interrupt(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// `Partial<Omit<WorktreeSetupStage, "id">>`; outer `None` keeps a field, `Some(None)` clears it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorktreeSetupStagePatch {
    pub status: Option<WorktreeSetupStageStatus>,
    pub started_at: Option<Option<String>>,
    pub ended_at: Option<Option<String>>,
    pub percent: Option<Option<i64>>,
    pub detail: Option<Option<String>>,
    pub tail: Option<Vec<String>>,
}

/// `TrackedSetup`.
#[derive(Clone)]
struct TrackedSetup {
    snapshot: WorktreeSetupSnapshot,
    fiber: Option<Arc<dyn SetupFiber>>,
}

#[derive(Debug, Clone)]
struct WorktreeSetupChange {
    thread_id: String,
    /// Boxed: the channel holds room for all of its items from the start.
    snapshot: Option<Box<WorktreeSetupSnapshot>>,
}

struct TrackerState {
    setups: HashMap<String, TrackedSetup>,
    retention_fibers: HashMap<String, (u64, JoinHandle<()>)>,
    /// Keep sequences increasing across setups so existing subscribers accept the next setup's first snapshot.
    last_sequence_by_thread: HashMap<String, u64>,
    next_retention_generation: u64,
}

struct Inner {
    state: Mutex<TrackerState>,
    changes: broadcast::Sender<WorktreeSetupChange>,
}

/// `WorktreeSetupTracker`. Clones share the same setups, retention timers, and change stream.
#[derive(Clone)]
pub struct WorktreeSetupTracker {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `clampText`.
fn clamp_text(text: &str, max_length: usize) -> String {
    if text.encode_utf16().count() <= max_length {
        return text.to_string();
    }
    let end = if splits_surrogate_pair(text, max_length - 1) {
        max_length - 2
    } else {
        max_length - 1
    };
    let units: Vec<u16> = text.encode_utf16().take(end).collect();
    format!("{}\u{2026}", String::from_utf16_lossy(&units))
}

/// `clampDetail`.
fn clamp_detail(detail: Option<&str>) -> Option<String> {
    detail.map(|detail| clamp_text(detail, WORKTREE_SETUP_DETAIL_MAX_LENGTH))
}

/// `nowIso`.
fn now_iso() -> String {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = since_epoch.map_or(0, |elapsed| elapsed.as_millis());
    format_iso_millis(i64::try_from(millis).unwrap_or(i64::MAX))
}

/// `emptyStage`.
fn empty_stage(id: WorktreeSetupStageId) -> WorktreeSetupStage {
    WorktreeSetupStage {
        id,
        status: WorktreeSetupStageStatus::Pending,
        started_at: None,
        ended_at: None,
        percent: None,
        detail: None,
        tail: Vec::new(),
    }
}

/// `make`.
pub fn make() -> WorktreeSetupTracker {
    let (changes, _) = broadcast::channel(1024);
    WorktreeSetupTracker {
        inner: Arc::new(Inner {
            state: Mutex::new(TrackerState {
                setups: HashMap::new(),
                retention_fibers: HashMap::new(),
                last_sequence_by_thread: HashMap::new(),
                next_retention_generation: 0,
            }),
            changes,
        }),
    }
}

/// `layer`.
pub fn layer() -> WorktreeSetupTracker {
    make()
}

impl WorktreeSetupTracker {
    fn publish(&self, thread_id: &str, snapshot: Option<WorktreeSetupSnapshot>) {
        let _ = self.inner.changes.send(WorktreeSetupChange {
            thread_id: thread_id.to_string(),
            snapshot: snapshot.map(Box::new),
        });
    }

    /// `modify`: bumps `sequence` and publishes while holding the lock to keep events ordered.
    fn modify(
        &self,
        thread_id: &str,
        mutate: impl FnOnce(TrackedSetup) -> TrackedSetup,
    ) -> Option<WorktreeSetupSnapshot> {
        let mut state = lock(&self.inner.state);
        let existing = state.setups.get(thread_id)?.clone();
        let next_tracked = mutate(existing.clone());
        let next_snapshot = WorktreeSetupSnapshot {
            sequence: existing.snapshot.sequence + 1,
            ..next_tracked.snapshot
        };
        state
            .last_sequence_by_thread
            .insert(thread_id.to_string(), next_snapshot.sequence);
        state.setups.insert(
            thread_id.to_string(),
            TrackedSetup {
                snapshot: next_snapshot.clone(),
                fiber: next_tracked.fiber,
            },
        );
        self.publish(thread_id, Some(next_snapshot.clone()));
        Some(next_snapshot)
    }

    /// `clearRetention`.
    fn clear_retention(&self, thread_id: &str) {
        let handle = lock(&self.inner.state)
            .retention_fibers
            .remove(thread_id)
            .map(|(_, handle)| handle);
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    fn remove_locked(&self, state: &mut TrackerState, thread_id: &str) {
        state.setups.remove(thread_id);
        state.last_sequence_by_thread.remove(thread_id);
        self.publish(thread_id, None);
    }

    /// `remove`.
    fn remove(&self, thread_id: &str) {
        let mut state = lock(&self.inner.state);
        self.remove_locked(&mut state, thread_id);
    }

    /// `begin`.
    pub fn begin(
        &self,
        thread_id: &str,
        branch: Option<&str>,
        base_ref: Option<&str>,
        stages: &[WorktreeSetupStageId],
        fiber: Option<Arc<dyn SetupFiber>>,
    ) {
        self.clear_retention(thread_id);
        let started_at = now_iso();
        let ordered: Vec<WorktreeSetupStage> = WORKTREE_SETUP_STAGE_ORDER
            .iter()
            .filter(|id| stages.contains(id))
            .map(|id| empty_stage(*id))
            .collect();
        let mut state = lock(&self.inner.state);
        let sequence = state
            .last_sequence_by_thread
            .get(thread_id)
            .map(|sequence| sequence + 1)
            .unwrap_or(0);
        let snapshot = WorktreeSetupSnapshot {
            thread_id: thread_id.to_string(),
            phase: WorktreeSetupPhase::Running,
            started_at,
            ended_at: None,
            branch: branch.map(str::to_string),
            base_ref: base_ref.map(str::to_string),
            worktree_path: None,
            setup_script: None,
            stages: ordered,
            error: None,
            sequence,
        };
        state
            .last_sequence_by_thread
            .insert(thread_id.to_string(), sequence);
        state.setups.insert(
            thread_id.to_string(),
            TrackedSetup {
                snapshot: snapshot.clone(),
                fiber,
            },
        );
        self.publish(thread_id, Some(snapshot));
    }

    /// `update`.
    pub fn update(
        &self,
        thread_id: &str,
        mutate: impl FnOnce(WorktreeSetupSnapshot) -> WorktreeSetupSnapshot,
    ) {
        self.modify(thread_id, |tracked| TrackedSetup {
            snapshot: mutate(tracked.snapshot),
            fiber: tracked.fiber,
        });
    }

    /// `stage`.
    pub fn stage(
        &self,
        thread_id: &str,
        stage_id: WorktreeSetupStageId,
        patch: WorktreeSetupStagePatch,
    ) {
        self.update(thread_id, |mut snapshot| {
            for entry in &mut snapshot.stages {
                if entry.id != stage_id {
                    continue;
                }
                if let Some(status) = patch.status {
                    entry.status = status;
                }
                if let Some(started_at) = patch.started_at.clone() {
                    entry.started_at = started_at;
                }
                if let Some(ended_at) = patch.ended_at.clone() {
                    entry.ended_at = ended_at;
                }
                if let Some(percent) = patch.percent {
                    entry.percent = percent;
                }
                if let Some(detail) = patch.detail.as_ref() {
                    entry.detail = clamp_detail(detail.as_deref());
                }
                if let Some(tail) = patch.tail.clone() {
                    entry.tail = tail;
                }
            }
            snapshot
        });
    }

    /// `stageStatus`; outer `detail: None` omits it, `Some(None)` clears it.
    pub fn stage_status(
        &self,
        thread_id: &str,
        stage_id: WorktreeSetupStageId,
        status: WorktreeSetupStageStatus,
        detail: Option<Option<&str>>,
    ) {
        let at = now_iso();
        self.update(thread_id, |mut snapshot| {
            for entry in &mut snapshot.stages {
                if entry.id != stage_id {
                    continue;
                }
                let started_at = entry.started_at.clone().or_else(|| {
                    if status == WorktreeSetupStageStatus::Pending {
                        None
                    } else {
                        Some(at.clone())
                    }
                });
                let ended_at = if status == WorktreeSetupStageStatus::Running
                    || status == WorktreeSetupStageStatus::Pending
                {
                    None
                } else {
                    entry.ended_at.clone().or_else(|| Some(at.clone()))
                };
                entry.status = status;
                entry.started_at = started_at;
                entry.ended_at = ended_at;
                if let Some(detail) = detail {
                    entry.detail = clamp_detail(detail);
                }
            }
            snapshot
        });
    }

    /// `appendTail`.
    pub fn append_tail(&self, thread_id: &str, stage_id: WorktreeSetupStageId, line: &str) {
        let clamped = clamp_text(line, WORKTREE_SETUP_TAIL_LINE_MAX_LENGTH);
        self.update(thread_id, |mut snapshot| {
            for entry in &mut snapshot.stages {
                if entry.id != stage_id {
                    continue;
                }
                entry.tail.push(clamped.clone());
                if entry.tail.len() > TAIL_LINE_LIMIT {
                    let excess = entry.tail.len() - TAIL_LINE_LIMIT;
                    entry.tail.drain(0..excess);
                }
            }
            snapshot
        });
    }

    /// `finish`.
    pub fn finish(
        &self,
        thread_id: &str,
        phase: WorktreeSetupPhase,
        error: Option<&str>,
    ) -> Option<WorktreeSetupSnapshot> {
        let ended_at = now_iso();
        let snapshot = self.modify(thread_id, |tracked| {
            let mut snapshot = tracked.snapshot;
            snapshot.stages = snapshot
                .stages
                .into_iter()
                .map(|entry| {
                    if entry.status != WorktreeSetupStageStatus::Running {
                        return entry;
                    }
                    let status = match phase {
                        WorktreeSetupPhase::Done => WorktreeSetupStageStatus::Done,
                        WorktreeSetupPhase::Cancelled => WorktreeSetupStageStatus::Skipped,
                        WorktreeSetupPhase::Running | WorktreeSetupPhase::Failed => {
                            WorktreeSetupStageStatus::Failed
                        }
                    };
                    WorktreeSetupStage {
                        status,
                        ended_at: Some(ended_at.clone()),
                        ..entry
                    }
                })
                .collect();
            snapshot.phase = phase;
            snapshot.ended_at = Some(ended_at.clone());
            snapshot.error = error.map(|error| clamp_text(error, WORKTREE_SETUP_ERROR_MAX_LENGTH));
            TrackedSetup {
                fiber: None,
                snapshot,
            }
        })?;
        self.clear_retention(thread_id);
        let generation = {
            let mut state = lock(&self.inner.state);
            let generation = state.next_retention_generation;
            state.next_retention_generation += 1;
            generation
        };
        let tracker = self.clone();
        let tracker_thread_id = thread_id.to_string();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(FINISHED_RETENTION).await;
            let mut state = lock(&tracker.inner.state);
            if state
                .retention_fibers
                .get(&tracker_thread_id)
                .map(|(saved, _)| *saved)
                == Some(generation)
            {
                state.retention_fibers.remove(&tracker_thread_id);
            }
            tracker.remove_locked(&mut state, &tracker_thread_id);
        });
        lock(&self.inner.state)
            .retention_fibers
            .insert(thread_id.to_string(), (generation, handle));
        Some(snapshot)
    }

    /// `markUncancellable`.
    pub fn mark_uncancellable(&self, thread_id: &str) {
        let mut state = lock(&self.inner.state);
        if let Some(existing) = state.setups.get(thread_id).cloned()
            && existing.fiber.is_some()
        {
            state.setups.insert(
                thread_id.to_string(),
                TrackedSetup {
                    snapshot: existing.snapshot,
                    fiber: None,
                },
            );
        }
    }

    /// `cancel`.
    pub async fn cancel(&self, thread_id: &str) -> bool {
        let tracked = {
            let state = lock(&self.inner.state);
            match state.setups.get(thread_id) {
                Some(tracked)
                    if tracked.snapshot.phase == WorktreeSetupPhase::Running
                        && tracked.fiber.is_some() =>
                {
                    tracked.clone()
                }
                _ => return false,
            }
        };
        if let Some(fiber) = tracked.fiber {
            fiber.interrupt().await;
            return true;
        }
        false
    }

    /// `get`.
    pub fn get(&self, thread_id: &str) -> Option<WorktreeSetupSnapshot> {
        lock(&self.inner.state)
            .setups
            .get(thread_id)
            .map(|tracked| tracked.snapshot.clone())
    }

    /// `stream`: emits the current snapshot first, then only newer snapshots for this thread.
    pub fn stream(
        &self,
        thread_id: &str,
    ) -> impl Stream<Item = Option<WorktreeSetupSnapshot>> + Send + use<> {
        let receiver = self.inner.changes.subscribe();
        let initial = self.get(thread_id);
        let last_sequence = initial
            .as_ref()
            .map(|snapshot| snapshot.sequence as i64)
            .unwrap_or(-1);
        let thread_id = thread_id.to_string();
        let state = StreamState {
            receiver,
            thread_id,
            last_sequence,
            pending_initial: Some(initial),
        };
        futures::stream::unfold(state, |mut state| async move {
            if let Some(initial) = state.pending_initial.take() {
                return Some((initial, state));
            }
            loop {
                match state.receiver.recv().await {
                    Ok(change) => {
                        if change.thread_id != state.thread_id {
                            continue;
                        }
                        if let Some(snapshot) = &change.snapshot {
                            if snapshot.sequence as i64 <= state.last_sequence {
                                continue;
                            }
                            state.last_sequence = snapshot.sequence as i64;
                        } else {
                            state.last_sequence = -1;
                        }
                        return Some((change.snapshot.map(|snapshot| *snapshot), state));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
    }
}

struct StreamState {
    receiver: broadcast::Receiver<WorktreeSetupChange>,
    thread_id: String,
    last_sequence: i64,
    pending_initial: Option<Option<WorktreeSetupSnapshot>>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use tokio::sync::oneshot;

    use super::*;

    const THREAD_ID: &str = "thread-1";

    fn fiber_from_sender(
        cancelled: Option<oneshot::Sender<()>>,
    ) -> (Arc<dyn SetupFiber>, Arc<AtomicBool>) {
        struct SignalFiber {
            sender: Mutex<Option<oneshot::Sender<()>>>,
            interrupted: Arc<AtomicBool>,
        }
        impl SetupFiber for SignalFiber {
            fn interrupt(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
                Box::pin(async move {
                    self.interrupted.store(true, Ordering::SeqCst);
                    if let Some(sender) = self.sender.lock().unwrap().take() {
                        let _ = sender.send(());
                    }
                })
            }
        }
        let interrupted = Arc::new(AtomicBool::new(false));
        (
            Arc::new(SignalFiber {
                sender: Mutex::new(cancelled),
                interrupted: Arc::clone(&interrupted),
            }),
            interrupted,
        )
    }

    #[tokio::test]
    async fn records_stage_transitions_checkout_progress_and_the_final_phase() {
        let tracker = make();
        tracker.begin(
            THREAD_ID,
            Some("feature"),
            Some("main"),
            &[
                WorktreeSetupStageId::Checkout,
                WorktreeSetupStageId::Fetch,
                WorktreeSetupStageId::Agent,
            ],
            None,
        );

        let initial = tracker.get(THREAD_ID).expect("initial");
        let ids: Vec<WorktreeSetupStageId> = initial.stages.iter().map(|stage| stage.id).collect();
        assert_eq!(
            ids,
            vec![
                WorktreeSetupStageId::Fetch,
                WorktreeSetupStageId::Checkout,
                WorktreeSetupStageId::Agent,
            ]
        );
        assert_eq!(initial.phase, WorktreeSetupPhase::Running);

        tracker.stage_status(
            THREAD_ID,
            WorktreeSetupStageId::Fetch,
            WorktreeSetupStageStatus::Running,
            None,
        );
        tracker.stage_status(
            THREAD_ID,
            WorktreeSetupStageId::Fetch,
            WorktreeSetupStageStatus::Done,
            Some(Some("origin/main at abc1234")),
        );
        tracker.stage_status(
            THREAD_ID,
            WorktreeSetupStageId::Checkout,
            WorktreeSetupStageStatus::Running,
            None,
        );
        tracker.stage(
            THREAD_ID,
            WorktreeSetupStageId::Checkout,
            WorktreeSetupStagePatch {
                percent: Some(Some(42)),
                detail: Some(Some("42 / 100 files".to_string())),
                ..WorktreeSetupStagePatch::default()
            },
        );
        tracker.finish(THREAD_ID, WorktreeSetupPhase::Failed, Some("boom"));

        let final_snapshot = tracker.get(THREAD_ID).expect("final");
        assert_eq!(final_snapshot.phase, WorktreeSetupPhase::Failed);
        assert_eq!(final_snapshot.error.as_deref(), Some("boom"));
        let fetch = &final_snapshot.stages[0];
        assert_eq!(fetch.status, WorktreeSetupStageStatus::Done);
        assert_eq!(fetch.detail.as_deref(), Some("origin/main at abc1234"));
        assert!(fetch.started_at.is_some());
        assert!(fetch.ended_at.is_some());
        let checkout = &final_snapshot.stages[1];
        assert_eq!(checkout.status, WorktreeSetupStageStatus::Failed);
        assert_eq!(checkout.percent, Some(42));
        let agent = &final_snapshot.stages[2];
        assert_eq!(agent.status, WorktreeSetupStageStatus::Pending);
        assert!(final_snapshot.sequence > initial.sequence);
    }

    #[tokio::test]
    async fn stream_emits_the_current_snapshot_first_and_then_only_newer_ones() {
        let tracker = make();
        tracker.begin(THREAD_ID, None, None, &[WorktreeSetupStageId::Agent], None);

        let mut stream = Box::pin(tracker.stream(THREAD_ID));
        let initial = stream.next().await.expect("initial");
        let initial_sequence = initial.expect("snapshot").sequence;
        let collector = tokio::spawn(async move {
            let mut snapshots = Vec::new();
            while let Some(snapshot) = stream.next().await {
                let sequence = snapshot.as_ref().map(|value| value.sequence);
                snapshots.push(snapshot);
                if sequence == Some(2) {
                    break;
                }
            }
            snapshots
        });
        tokio::task::yield_now().await;
        tracker.stage_status(
            THREAD_ID,
            WorktreeSetupStageId::Agent,
            WorktreeSetupStageStatus::Running,
            None,
        );
        tracker.append_tail(THREAD_ID, WorktreeSetupStageId::Agent, "line 1");

        let snapshots = collector.await.expect("collector");
        let mut sequences: Vec<i64> = vec![initial_sequence as i64];
        sequences.extend(snapshots.iter().map(|snapshot| {
            snapshot
                .as_ref()
                .map(|value| value.sequence as i64)
                .unwrap_or(-1)
        }));
        assert_eq!(sequences.last().copied(), Some(2));
        let mut sorted = sequences.clone();
        sorted.sort();
        assert_eq!(sequences, sorted);
        let last = snapshots.last().and_then(|snapshot| snapshot.as_ref());
        let tail = last
            .and_then(|snapshot| snapshot.stages.first())
            .map(|stage| stage.tail.clone());
        assert_eq!(tail, Some(vec!["line 1".to_string()]));
    }

    #[tokio::test]
    async fn a_new_setup_on_the_same_thread_keeps_sequences_increasing() {
        let tracker = make();
        tracker.begin(
            THREAD_ID,
            Some("first"),
            None,
            &[WorktreeSetupStageId::Agent],
            None,
        );
        tracker.finish(THREAD_ID, WorktreeSetupPhase::Failed, Some("boom"));
        let failed_sequence = tracker
            .get(THREAD_ID)
            .map(|snapshot| snapshot.sequence)
            .unwrap_or(0);

        let mut stream = Box::pin(tracker.stream(THREAD_ID));
        let initial = stream.next().await.expect("initial").expect("snapshot");
        assert_eq!(initial.branch.as_deref(), Some("first"));
        let collector = tokio::spawn(async move {
            let mut snapshots = Vec::new();
            while let Some(snapshot) = stream.next().await {
                let done = snapshot
                    .as_ref()
                    .map(|value| value.branch.as_deref() == Some("second"))
                    .unwrap_or(false);
                snapshots.push(snapshot);
                if done {
                    break;
                }
            }
            snapshots
        });
        tokio::task::yield_now().await;
        tracker.begin(
            THREAD_ID,
            Some("second"),
            None,
            &[WorktreeSetupStageId::Agent],
            None,
        );

        let snapshots = collector.await.expect("collector");
        let last = snapshots
            .last()
            .and_then(|snapshot| snapshot.as_ref())
            .expect("last snapshot");
        assert_eq!(last.phase, WorktreeSetupPhase::Running);
        assert!(last.sequence > failed_sequence);
    }

    #[tokio::test]
    async fn cancel_interrupts_the_bootstrap_fiber_and_reports_whether_one_was_running() {
        let tracker = make();
        let (sender, receiver) = oneshot::channel();
        let (fiber, interrupted) = fiber_from_sender(Some(sender));
        let task = tokio::spawn(async move {
            let _ = receiver.await;
        });
        tracker.begin(
            THREAD_ID,
            None,
            None,
            &[WorktreeSetupStageId::Agent],
            Some(fiber),
        );

        assert!(tracker.cancel(THREAD_ID).await);
        assert!(interrupted.load(Ordering::SeqCst));
        assert!(task.await.is_ok());

        tracker.finish(THREAD_ID, WorktreeSetupPhase::Cancelled, None);
        assert!(!tracker.cancel(THREAD_ID).await);
        assert!(!tracker.cancel("unknown").await);
    }

    #[tokio::test]
    async fn mark_uncancellable_makes_a_later_cancel_a_no_op_while_the_setup_keeps_running() {
        let tracker = make();
        let (sender, receiver) = oneshot::channel();
        let (fiber, interrupted) = fiber_from_sender(Some(sender));
        let task = tokio::spawn(async move {
            let _ = receiver.await;
        });
        tracker.begin(
            THREAD_ID,
            None,
            None,
            &[WorktreeSetupStageId::Agent],
            Some(fiber),
        );

        tracker.mark_uncancellable(THREAD_ID);
        assert!(!tracker.cancel(THREAD_ID).await);
        assert_eq!(
            tracker.get(THREAD_ID).map(|snapshot| snapshot.phase),
            Some(WorktreeSetupPhase::Running)
        );
        assert!(!interrupted.load(Ordering::SeqCst));
        task.abort();
    }

    #[tokio::test]
    async fn clamps_stage_detail_and_finish_error_without_splitting_surrogate_pairs() {
        let tracker = make();
        tracker.begin(THREAD_ID, None, None, &[WorktreeSetupStageId::Agent], None);

        let detail = format!("{}\u{1F680}tail", "a".repeat(198));
        let error = format!("{}\u{1F680}tail", "e".repeat(998));
        tracker.stage_status(
            THREAD_ID,
            WorktreeSetupStageId::Agent,
            WorktreeSetupStageStatus::Running,
            Some(Some(&detail)),
        );
        tracker.finish(THREAD_ID, WorktreeSetupPhase::Failed, Some(&error));

        let final_snapshot = tracker.get(THREAD_ID).expect("final");
        assert_eq!(
            final_snapshot.stages[0].detail.as_deref(),
            Some(format!("{}\u{2026}", "a".repeat(198)).as_str())
        );
        assert_eq!(
            final_snapshot.error.as_deref(),
            Some(format!("{}\u{2026}", "e".repeat(998)).as_str())
        );
    }
}
