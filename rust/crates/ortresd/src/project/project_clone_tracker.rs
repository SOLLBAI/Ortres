#![allow(dead_code, clippy::result_large_err)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, OwnedMutexGuard, watch};
use tokio::task::AbortHandle;

use super::git_clone_progress::{GitCloneProgressLine, parse_git_clone_progress_line};
use crate::source_control::source_control_repository_service::{
    RepositoryFailure, redact_remote_url,
};

pub const PROJECT_CLONE_DETAIL_MAX_LENGTH: usize = 200;
pub const PROJECT_CLONE_ERROR_MAX_LENGTH: usize = 1000;
pub const STALL_AFTER: Duration = Duration::from_secs(20);
pub const DONE_RETENTION: Duration = Duration::from_secs(30);

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
pub type ProjectCloneProgressCallback = Arc<dyn Fn(ProjectCloneProgress) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectCloneStage {
    Connecting,
    Counting,
    Receiving,
    Resolving,
    Checkout,
}

impl ProjectCloneStage {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "connecting" => Some(Self::Connecting),
            "counting" => Some(Self::Counting),
            "receiving" => Some(Self::Receiving),
            "resolving" => Some(Self::Resolving),
            "checkout" => Some(Self::Checkout),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectClonePhase {
    Running,
    Done,
    Failed,
    Cancelled,
}

impl ProjectClonePhase {
    pub fn is_terminal(self) -> bool {
        self != Self::Running
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceControlCloneProtocol {
    #[default]
    Auto,
    Ssh,
    Https,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlRepositoryInfo {
    pub provider: String,
    pub name_with_owner: String,
    pub url: String,
    pub ssh_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlRepositoryError {
    pub provider: String,
    pub operation: String,
    pub detail: String,
}

impl fmt::Display for SourceControlRepositoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Source control repository operation {} failed for {}: {}",
            self.operation, self.provider, self.detail
        )
    }
}

impl std::error::Error for SourceControlRepositoryError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCloneSnapshot {
    pub project_id: String,
    pub remote_url: String,
    pub destination_path: String,
    pub repository: Option<SourceControlRepositoryInfo>,
    pub phase: ProjectClonePhase,
    pub stage: ProjectCloneStage,
    pub percent: Option<u8>,
    pub detail: Option<String>,
    #[serde(default)]
    pub stalled: bool,
    pub error: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCloneProgress {
    pub stage: ProjectCloneStage,
    pub percent: Option<u8>,
    pub detail: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCloneStartInput {
    pub project_id: String,
    pub title: String,
    pub created_at: String,
    pub provider: Option<String>,
    pub repository: Option<String>,
    pub remote_url: Option<String>,
    pub destination_path: String,
    pub protocol: Option<SourceControlCloneProtocol>,
}

/// The URL may carry credentials.
impl fmt::Debug for ProjectCloneStartInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        (formatter.debug_struct("ProjectCloneStartInput"))
            .field("project_id", &self.project_id)
            .field("provider", &self.provider)
            .field("repository", &self.repository)
            .field(
                "remote_url",
                &self.remote_url.as_deref().map(redact_remote_url),
            )
            .field("destination_path", &self.destination_path)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCloneStartResult {
    pub project_id: String,
    pub cwd: String,
    pub remote_url: String,
    pub repository: Option<SourceControlRepositoryInfo>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedProjectClone {
    pub destination_path: String,
    pub remote_url: String,
    /// What git is given; may carry credentials and never leaves the server.
    pub clone_url: String,
    pub repository: Option<SourceControlRepositoryInfo>,
}

impl fmt::Debug for PreparedProjectClone {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        (formatter.debug_struct("PreparedProjectClone"))
            .field("destination_path", &self.destination_path)
            .field("remote_url", &self.remote_url)
            .field("clone_url", &redact_remote_url(&self.clone_url))
            .field("repository", &self.repository)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CloneRepositoryRequest {
    /// May carry credentials.
    pub remote_url: String,
    pub destination_path: String,
    pub protocol: SourceControlCloneProtocol,
}

impl fmt::Debug for CloneRepositoryRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        (formatter.debug_struct("CloneRepositoryRequest"))
            .field("remote_url", &redact_remote_url(&self.remote_url))
            .field("destination_path", &self.destination_path)
            .field("protocol", &self.protocol)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneRepositoryResult {
    pub cwd: String,
    pub remote_url: String,
    pub repository: Option<SourceControlRepositoryInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateProjectInput {
    pub project_id: String,
    pub title: String,
    pub workspace_root: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnClonedInput {
    pub project_id: String,
    pub workspace_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCloneCreateError {
    Conflict { conflicting_project_id: String },
    Other(String),
}

impl fmt::Display for ProjectCloneCreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict {
                conflicting_project_id,
            } => write!(
                formatter,
                "A project already owns this destination: {conflicting_project_id}"
            ),
            Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ProjectCloneCreateError {}

#[derive(Debug, Clone, PartialEq)]
pub enum ProjectCloneStartError {
    Repository(RepositoryFailure),
    Dispatch(String),
}

impl fmt::Display for ProjectCloneStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repository(error) => error.fmt(formatter),
            Self::Dispatch(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ProjectCloneStartError {}

pub trait ProjectCloneRepository: Send + Sync {
    fn prepare_clone(
        &self,
        input: ProjectCloneStartInput,
    ) -> BoxFuture<Result<PreparedProjectClone, RepositoryFailure>>;

    fn clone_repository(
        &self,
        request: CloneRepositoryRequest,
        on_progress: ProjectCloneProgressCallback,
    ) -> BoxFuture<Result<CloneRepositoryResult, SourceControlRepositoryError>>;

    fn discard_clone(&self, destination_path: String) -> BoxFuture<Result<(), RepositoryFailure>>;

    /// Resolves once no git writes the destination any more. By default a run ends with its
    /// future.
    fn settled(&self, _destination_path: String) -> BoxFuture<()> {
        Box::pin(std::future::ready(()))
    }
}

pub trait ProjectCloneHooks: Send + Sync {
    fn create_project(
        &self,
        input: CreateProjectInput,
    ) -> BoxFuture<Result<(), ProjectCloneCreateError>>;

    fn on_cloned(&self, input: OnClonedInput) -> BoxFuture<Result<(), String>>;
}

pub trait CloneClock: Send + Sync {
    fn now_iso(&self) -> String;
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
}

pub trait ClonePulse: Send + Sync {
    fn notify(&self);
    fn wait(&self) -> BoxFuture<()>;
}

pub trait ClonePulseFactory: Send + Sync {
    fn create(&self) -> Arc<dyn ClonePulse>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl CloneClock for SystemClock {
    fn now_iso(&self) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            // `iso::format` takes whole milliseconds.
            .map(|duration| duration.as_millis() as f64)
            .unwrap_or(0.0);
        crate::iso::format(millis).unwrap_or_default()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(async move {
            tokio::time::sleep(duration).await;
        })
    }
}

struct NotifyPulse {
    notify: Arc<Notify>,
}

impl ClonePulse for NotifyPulse {
    fn notify(&self) {
        self.notify.notify_one();
    }

    fn wait(&self) -> BoxFuture<()> {
        let notify = self.notify.clone();
        Box::pin(async move {
            notify.notified().await;
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPulseFactory;

impl ClonePulseFactory for SystemPulseFactory {
    fn create(&self) -> Arc<dyn ClonePulse> {
        Arc::new(NotifyPulse {
            notify: Arc::new(Notify::new()),
        })
    }
}

pub fn clamp_utf16(text: &str, max_length: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max_length {
        return text.to_string();
    }
    if max_length == 0 {
        return String::new();
    }
    let mut end = max_length - 1;
    if end > 0
        && end < units.len()
        && (0xd800..=0xdbff).contains(&units[end - 1])
        && (0xdc00..=0xdfff).contains(&units[end])
    {
        end -= 1;
    }
    let mut clamped = String::from_utf16_lossy(&units[..end]);
    clamped.push('…');
    clamped
}

pub fn progress_from_git_line(line: GitCloneProgressLine) -> Option<ProjectCloneProgress> {
    let stage = ProjectCloneStage::parse(&line.stage)?;
    let percent = line
        .percent
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.0, 100.0).round() as u8);
    Some(ProjectCloneProgress {
        stage,
        percent,
        detail: line.detail,
    })
}

pub fn progress_from_git_output(output: &str) -> Option<ProjectCloneProgress> {
    parse_git_clone_progress_line(output).and_then(progress_from_git_line)
}

#[derive(Clone)]
struct TrackedInput {
    clone_url: String,
    destination_path: String,
    repository: Option<SourceControlRepositoryInfo>,
    protocol: SourceControlCloneProtocol,
}

#[derive(Clone)]
struct RunHandle {
    cancel_tx: watch::Sender<bool>,
    done_tx: watch::Sender<bool>,
}

struct TrackedClone {
    snapshot: ProjectCloneSnapshot,
    run: Option<RunHandle>,
    hooks: Arc<dyn ProjectCloneHooks>,
    input: TrackedInput,
    /// The repository is on disk: nothing may delete it, and a retry only runs the hook again.
    checked_out: bool,
}

struct RetentionEntry {
    token: u64,
    abort: AbortHandle,
}

struct State {
    clones: IndexMap<String, TrackedClone>,
    retention: HashMap<String, RetentionEntry>,
    /// The newest list: a slow subscriber skips the ones before it.
    changes: watch::Sender<Vec<ProjectCloneSnapshot>>,
    sequence: u64,
    next_retention_token: u64,
    /// No clone starts any more.
    closed: bool,
}

impl State {
    fn new() -> Self {
        Self {
            clones: IndexMap::new(),
            retention: HashMap::new(),
            changes: watch::Sender::new(Vec::new()),
            sequence: 0,
            next_retention_token: 0,
            closed: false,
        }
    }

    fn list(&self) -> Vec<ProjectCloneSnapshot> {
        self.clones
            .values()
            .map(|tracked| tracked.snapshot.clone())
            .collect()
    }

    fn publish(&self) {
        if self.changes.receiver_count() > 0 {
            self.changes.send_replace(self.list());
        }
    }
}

struct Inner {
    state: Mutex<State>,
    /// Serializes actions on the shared entry and folder, so that a retry cannot race its clone.
    action_lock: Arc<tokio::sync::Mutex<()>>,
    repository: Arc<dyn ProjectCloneRepository>,
    clock: Arc<dyn CloneClock>,
    pulse_factory: Arc<dyn ClonePulseFactory>,
}

impl Inner {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, project_id: &str) -> Option<ProjectCloneSnapshot> {
        self.lock_state()
            .clones
            .get(project_id)
            .map(|tracked| tracked.snapshot.clone())
    }

    fn publish(&self) {
        self.lock_state().publish();
    }

    fn mark_checked_out(&self, project_id: &str) {
        if let Some(tracked) = self.lock_state().clones.get_mut(project_id) {
            tracked.checked_out = true;
        }
    }

    fn checked_out(&self, project_id: &str) -> bool {
        self.lock_state()
            .clones
            .get(project_id)
            .is_some_and(|tracked| tracked.checked_out)
    }

    fn modify(
        &self,
        project_id: &str,
        mutate: impl FnOnce(&mut TrackedClone),
    ) -> Option<ProjectCloneSnapshot> {
        let mut state = self.lock_state();
        let next_snapshot = {
            if !state.clones.contains_key(project_id) {
                return None;
            }
            state.sequence += 1;
            let sequence = state.sequence;
            let tracked = state.clones.get_mut(project_id)?;
            mutate(tracked);
            tracked.snapshot.sequence = sequence;
            tracked.snapshot.clone()
        };
        state.publish();
        Some(next_snapshot)
    }

    fn remove(&self, project_id: &str) {
        let mut state = self.lock_state();
        state.clones.shift_remove(project_id);
        state.publish();
    }

    fn remove_if_retention(&self, project_id: &str, token: u64) {
        let mut state = self.lock_state();
        if state
            .retention
            .get(project_id)
            .is_none_or(|entry| entry.token != token)
        {
            return;
        }
        state.retention.remove(project_id);
        state.clones.shift_remove(project_id);
        state.publish();
    }

    fn clear_retention(&self, project_id: &str) {
        let entry = self.lock_state().retention.remove(project_id);
        if let Some(entry) = entry {
            entry.abort.abort();
        }
    }

    fn schedule_removal(self: &Arc<Self>, clock: Arc<dyn CloneClock>, project_id: &str) {
        self.clear_retention(project_id);
        let token = {
            let mut state = self.lock_state();
            state.next_retention_token += 1;
            state.next_retention_token
        };
        let project_id_for_task = project_id.to_string();
        let inner = Arc::clone(self);
        let handle = tokio::spawn(async move {
            clock.sleep(DONE_RETENTION).await;
            inner.remove_if_retention(&project_id_for_task, token);
        })
        .abort_handle();
        self.lock_state().retention.insert(
            project_id.to_string(),
            RetentionEntry {
                token,
                abort: handle,
            },
        );
    }

    fn move_claim(&self, from: &str, to: &str) -> bool {
        let mut state = self.lock_state();
        if !state.clones.contains_key(from) || state.clones.contains_key(to) {
            return false;
        }
        let Some(mut claim) = state.clones.shift_remove(from) else {
            return false;
        };
        claim.snapshot.project_id = to.to_string();
        state.clones.insert(to.to_string(), claim);
        true
    }

    fn progress(&self, project_id: &str, update: ProjectCloneProgress) {
        let clamped_detail = update
            .detail
            .map(|detail| clamp_utf16(&detail, PROJECT_CLONE_DETAIL_MAX_LENGTH));
        self.modify(project_id, |tracked| {
            tracked.snapshot.stage = update.stage;
            tracked.snapshot.percent = update.percent.map(|percent| percent.min(100));
            tracked.snapshot.detail = clamped_detail;
            tracked.snapshot.stalled = false;
        });
    }

    fn mark_stalled(&self, project_id: &str) {
        self.modify(project_id, |tracked| {
            tracked.snapshot.stalled = true;
        });
    }

    fn finish(self: &Arc<Self>, project_id: &str, phase: ProjectClonePhase, error: Option<String>) {
        let ended_at = self.clock.now_iso();
        let clamped_error = error.map(|error| clamp_utf16(&error, PROJECT_CLONE_ERROR_MAX_LENGTH));
        self.modify(project_id, |tracked| {
            tracked.run = None;
            tracked.snapshot.phase = phase;
            tracked.snapshot.ended_at = Some(ended_at);
            if phase == ProjectClonePhase::Done {
                tracked.snapshot.percent = Some(100);
            }
            tracked.snapshot.stalled = false;
            tracked.snapshot.error = clamped_error;
        });
        if phase == ProjectClonePhase::Done {
            self.schedule_removal(Arc::clone(&self.clock), project_id);
        }
    }

    /// Creates the project of a claimed clone, then starts git.
    async fn create_and_launch(
        self: &Arc<Self>,
        input: ProjectCloneStartInput,
        prepared: PreparedProjectClone,
        hooks: Arc<dyn ProjectCloneHooks>,
    ) -> Result<ProjectCloneStartResult, ProjectCloneStartError> {
        let created = hooks.create_project(CreateProjectInput {
            project_id: input.project_id.clone(),
            title: input.title,
            workspace_root: prepared.destination_path.clone(),
            created_at: input.created_at,
        });
        let project_id = match created.await {
            Ok(()) => input.project_id,
            // A failed clone's project still owns its empty folder after a restart forgets the
            // clone; clone for that project instead.
            Err(ProjectCloneCreateError::Conflict {
                conflicting_project_id,
            }) if self.move_claim(&input.project_id, &conflicting_project_id) => {
                conflicting_project_id
            }
            Err(ProjectCloneCreateError::Conflict { .. }) => {
                self.remove(&input.project_id);
                return Err(already_in_progress(input.provider.as_deref()));
            }
            Err(ProjectCloneCreateError::Other(message)) => {
                self.remove(&input.project_id);
                return Err(ProjectCloneStartError::Dispatch(message));
            }
        };
        self.publish();
        self.launch(&project_id);
        Ok(ProjectCloneStartResult {
            project_id,
            cwd: prepared.destination_path,
            remote_url: prepared.remote_url,
            repository: prepared.repository,
        })
    }

    fn launch(self: &Arc<Self>, project_id: &str) {
        let (hooks, input, checked_out, run) = {
            let mut state = self.lock_state();
            if state.closed {
                drop(state);
                self.finish(project_id, ProjectClonePhase::Cancelled, None);
                return;
            }
            let Some(tracked) = state.clones.get_mut(project_id) else {
                return;
            };
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (done_tx, _) = watch::channel(false);
            tracked.run = Some(RunHandle {
                cancel_tx: cancel_tx.clone(),
                done_tx: done_tx.clone(),
            });
            (
                Arc::clone(&tracked.hooks),
                tracked.input.clone(),
                tracked.checked_out,
                (cancel_tx, cancel_rx, done_tx),
            )
        };

        let inner = Arc::clone(self);
        let project_id = project_id.to_string();
        let repository = Arc::clone(&self.repository);
        let clock = Arc::clone(&self.clock);
        let pulse_factory = Arc::clone(&self.pulse_factory);
        tokio::spawn(async move {
            let (cancel_tx, mut cancel_rx, done_tx) = run;
            let _ = cancel_tx;
            let pulse = pulse_factory.create();
            let progress_pulse = Arc::clone(&pulse);
            let progress_inner = Arc::clone(&inner);
            let progress_project_id = project_id.clone();
            let on_progress: ProjectCloneProgressCallback = Arc::new(move |update| {
                progress_pulse.notify();
                progress_inner.progress(&progress_project_id, update);
            });

            let request = CloneRepositoryRequest {
                remote_url: input.clone_url.clone(),
                destination_path: input.destination_path.clone(),
                protocol: input.protocol,
            };
            let cloned = if checked_out {
                CloneOutcome::Done
            } else {
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => CloneOutcome::Cancelled,
                    result = repository.clone_repository(request, on_progress) => match result {
                        Ok(_) => CloneOutcome::Done,
                        Err(error) => CloneOutcome::Failed(error.detail),
                    },
                    never = watch_for_stall(&inner, &project_id, &*pulse, &*clock) => match never {},
                }
            };

            match cloned {
                CloneOutcome::Cancelled => {
                    inner.finish(&project_id, ProjectClonePhase::Cancelled, None);
                    done_tx.send_replace(true);
                }
                CloneOutcome::Failed(error) => {
                    inner.finish(&project_id, ProjectClonePhase::Failed, Some(error));
                    done_tx.send_replace(true);
                }
                CloneOutcome::Done => {
                    // The clone is done only once its project shows it, so a failed hook is
                    // a failed clone.
                    inner.mark_checked_out(&project_id);
                    let finished = hooks
                        .on_cloned(OnClonedInput {
                            project_id: project_id.clone(),
                            workspace_root: input.destination_path,
                        })
                        .await;
                    match finished {
                        Ok(()) => inner.finish(&project_id, ProjectClonePhase::Done, None),
                        Err(error) => {
                            inner.finish(&project_id, ProjectClonePhase::Failed, Some(error));
                        }
                    }
                    done_tx.send_replace(true);
                }
            }
        });
    }
}

enum CloneOutcome {
    Done,
    Failed(String),
    Cancelled,
}

/// Marks the clone stalled once, then waits for git to speak again.
async fn watch_for_stall(
    inner: &Inner,
    project_id: &str,
    pulse: &dyn ClonePulse,
    clock: &dyn CloneClock,
) -> Infallible {
    loop {
        let spoke = {
            let wait = pulse.wait();
            let sleep = clock.sleep(STALL_AFTER);
            tokio::pin!(wait);
            tokio::pin!(sleep);
            tokio::select! {
                _ = &mut wait => true,
                _ = &mut sleep => false,
            }
        };
        if !spoke {
            inner.mark_stalled(project_id);
            pulse.wait().await;
        }
    }
}

async fn stop_run(run: RunHandle) {
    let mut done = run.done_tx.subscribe();
    let _ = run.cancel_tx.send(true);
    let finished = *done.borrow();
    if !finished {
        let _ = done.changed().await;
    }
}

fn already_in_progress(provider: Option<&str>) -> ProjectCloneStartError {
    ProjectCloneStartError::Repository(
        SourceControlRepositoryError {
            provider: provider.unwrap_or("unknown").to_string(),
            operation: "cloneRepository".to_string(),
            detail: "A clone into this destination is already in progress.".to_string(),
        }
        .into(),
    )
}

/// `Effect.uninterruptible`: goes on when its caller stops waiting.
async fn uninterruptible<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    match tokio::spawn(work).await {
        Ok(value) => value,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime is shutting down, so nothing polls this again.
            Err(_) => std::future::pending().await,
        },
    }
}

/// The clones as they were, then the newest list after each change.
pub struct ProjectCloneSubscription {
    initial: Vec<ProjectCloneSnapshot>,
    receiver: watch::Receiver<Vec<ProjectCloneSnapshot>>,
}

impl ProjectCloneSubscription {
    pub fn initial(&self) -> &[ProjectCloneSnapshot] {
        &self.initial
    }

    pub fn take_initial(&mut self) -> Vec<ProjectCloneSnapshot> {
        std::mem::take(&mut self.initial)
    }

    /// `None` once the tracker is gone.
    pub async fn recv(&mut self) -> Option<Vec<ProjectCloneSnapshot>> {
        self.receiver.changed().await.ok()?;
        Some(self.receiver.borrow_and_update().clone())
    }
}

#[derive(Clone)]
pub struct ProjectCloneTracker {
    inner: Arc<Inner>,
}

impl ProjectCloneTracker {
    pub fn new(
        repository: Arc<dyn ProjectCloneRepository>,
        clock: Arc<dyn CloneClock>,
        pulse_factory: Arc<dyn ClonePulseFactory>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::new()),
                action_lock: Arc::default(),
                repository,
                clock,
                pulse_factory,
            }),
        }
    }

    pub fn with_system_clock(repository: Arc<dyn ProjectCloneRepository>) -> Self {
        Self::new(
            repository,
            Arc::new(SystemClock),
            Arc::new(SystemPulseFactory),
        )
    }

    pub fn get(&self, project_id: &str) -> Option<ProjectCloneSnapshot> {
        self.inner.get(project_id)
    }

    pub fn list(&self) -> Vec<ProjectCloneSnapshot> {
        self.inner.lock_state().list()
    }

    pub fn subscribe(&self) -> ProjectCloneSubscription {
        // Under one lock, so that no change falls between the list and the changes after it.
        let state = self.inner.lock_state();
        ProjectCloneSubscription {
            initial: state.list(),
            receiver: state.changes.subscribe(),
        }
    }

    async fn action(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.inner.action_lock).lock_owned().await
    }

    pub async fn start(
        &self,
        input: ProjectCloneStartInput,
        hooks: Arc<dyn ProjectCloneHooks>,
    ) -> Result<ProjectCloneStartResult, ProjectCloneStartError> {
        let action = self.action().await;
        let prepared = self
            .inner
            .repository
            .prepare_clone(input.clone())
            .await
            .map_err(ProjectCloneStartError::Repository)?;
        self.claim(action, input, prepared, hooks).await
    }

    /// `start` with a clone Node prepared.
    pub async fn start_prepared(
        &self,
        input: ProjectCloneStartInput,
        prepared: PreparedProjectClone,
        hooks: Arc<dyn ProjectCloneHooks>,
    ) -> Result<ProjectCloneStartResult, ProjectCloneStartError> {
        let action = self.action().await;
        self.claim(action, input, prepared, hooks).await
    }

    async fn claim(
        &self,
        action: OwnedMutexGuard<()>,
        input: ProjectCloneStartInput,
        prepared: PreparedProjectClone,
        hooks: Arc<dyn ProjectCloneHooks>,
    ) -> Result<ProjectCloneStartResult, ProjectCloneStartError> {
        let started_at = self.inner.clock.now_iso();

        let claim = {
            let mut state = self.inner.lock_state();
            state.sequence += 1;
            let sequence = state.sequence;
            let overlapping: Vec<String> = state
                .clones
                .values()
                .filter(|tracked| {
                    tracked.snapshot.project_id == input.project_id
                        || tracked.input.destination_path == prepared.destination_path
                })
                .map(|tracked| tracked.snapshot.project_id.clone())
                .collect();
            if overlapping.iter().any(|id| {
                state
                    .clones
                    .get(id)
                    .is_some_and(|tracked| tracked.snapshot.phase == ProjectClonePhase::Running)
            }) {
                return Err(already_in_progress(input.provider.as_deref()));
            }
            let mut aborts = Vec::new();
            for id in overlapping.iter().chain(std::iter::once(&input.project_id)) {
                if let Some(entry) = state.retention.remove(id) {
                    aborts.push(entry.abort);
                }
            }
            for id in &overlapping {
                state.clones.shift_remove(id);
            }
            let snapshot = ProjectCloneSnapshot {
                project_id: input.project_id.clone(),
                remote_url: prepared.remote_url.clone(),
                destination_path: prepared.destination_path.clone(),
                repository: prepared.repository.clone(),
                phase: ProjectClonePhase::Running,
                stage: ProjectCloneStage::Connecting,
                percent: None,
                detail: None,
                stalled: false,
                error: None,
                started_at,
                ended_at: None,
                sequence,
            };
            let tracked = TrackedClone {
                snapshot,
                run: None,
                hooks: Arc::clone(&hooks),
                input: TrackedInput {
                    clone_url: prepared.clone_url.clone(),
                    destination_path: prepared.destination_path.clone(),
                    repository: prepared.repository.clone(),
                    protocol: input.protocol.unwrap_or_default(),
                },
                checked_out: false,
            };
            state.clones.insert(input.project_id.clone(), tracked);
            for abort in aborts {
                abort.abort();
            }
            overlapping
        };
        for superseded in &claim {
            self.inner.clear_retention(superseded);
        }

        // Finishes or releases the claim although the client left: a claim without a run could be
        // neither cancelled nor retried.
        let inner = Arc::clone(&self.inner);
        uninterruptible(async move {
            let _action = action;
            inner.create_and_launch(input, prepared, hooks).await
        })
        .await
    }

    pub async fn cancel(&self, project_id: &str) -> bool {
        let action = self.action().await;
        let (run, destination) = {
            let state = self.inner.lock_state();
            let Some(tracked) = state.clones.get(project_id) else {
                return false;
            };
            if tracked.snapshot.phase != ProjectClonePhase::Running || tracked.checked_out {
                return false;
            }
            let Some(run) = tracked.run.clone() else {
                return false;
            };
            (run, tracked.input.destination_path.clone())
        };
        // Finishes although the client left: git would be gone, but what it wrote would stay.
        let (inner, project_id) = (Arc::clone(&self.inner), project_id.to_owned());
        uninterruptible(async move {
            let _action = action;
            stop_run(run).await;
            let phase = inner.get(&project_id).map(|snapshot| snapshot.phase);
            if phase == Some(ProjectClonePhase::Running) {
                inner.finish(&project_id, ProjectClonePhase::Cancelled, None);
            }
            // The clone may have finished while the cancel was on its way.
            if !inner.checked_out(&project_id) {
                let _ = inner.repository.discard_clone(destination).await;
            }
            true
        })
        .await
    }

    pub async fn retry(&self, project_id: &str) -> Result<bool, RepositoryFailure> {
        let _action = self.action().await;
        let (destination, checked_out) = {
            let state = self.inner.lock_state();
            let Some(tracked) = state.clones.get(project_id) else {
                return Ok(false);
            };
            if !matches!(
                tracked.snapshot.phase,
                ProjectClonePhase::Failed | ProjectClonePhase::Cancelled
            ) {
                return Ok(false);
            }
            (tracked.input.destination_path.clone(), tracked.checked_out)
        };
        if !checked_out {
            self.inner.repository.discard_clone(destination).await?;
        }
        let started_at = self.inner.clock.now_iso();
        self.inner.modify(project_id, |tracked| {
            tracked.run = None;
            tracked.snapshot.phase = ProjectClonePhase::Running;
            tracked.snapshot.stage = ProjectCloneStage::Connecting;
            tracked.snapshot.percent = None;
            tracked.snapshot.detail = None;
            tracked.snapshot.stalled = false;
            tracked.snapshot.error = None;
            tracked.snapshot.started_at = started_at;
            tracked.snapshot.ended_at = None;
        });
        self.inner.launch(project_id);
        Ok(true)
    }

    pub async fn discard(&self, project_id: &str) {
        let action = self.action().await;
        let (run, destination) = {
            let state = self.inner.lock_state();
            let Some(tracked) = state.clones.get(project_id) else {
                return;
            };
            // A finished checkout has nothing to stop: only its hook may still run.
            let run = tracked.run.clone().filter(|_| !tracked.checked_out);
            (run, tracked.input.destination_path.clone())
        };
        let (inner, project_id) = (Arc::clone(&self.inner), project_id.to_owned());
        uninterruptible(async move {
            let _action = action;
            if let Some(run) = run {
                stop_run(run).await;
            }
            if !inner.checked_out(&project_id) {
                let _ = inner.repository.discard_clone(destination).await;
            }
            inner.clear_retention(&project_id);
            inner.remove(&project_id);
        })
        .await;
    }

    #[cfg(test)]
    pub(crate) fn subscribers(&self) -> usize {
        self.inner.lock_state().changes.receiver_count()
    }

    /// The finalizer of `cloneScope`: stops every clone that is running and waits for its git. A
    /// checkout that is only being recorded is left alone.
    pub async fn close(&self) {
        let running: Vec<_> = {
            let mut state = self.inner.lock_state();
            state.closed = true;
            (state.clones.values())
                .filter(|tracked| !tracked.checked_out)
                .filter_map(|tracked| {
                    Some((tracked.run.clone()?, tracked.input.destination_path.clone()))
                })
                .collect()
        };
        futures::future::join_all(running.into_iter().map(|(run, destination)| async {
            stop_run(run).await;
            self.inner.repository.settled(destination).await;
        }))
        .await;
    }
}

/// Every dispatch transport runs this before normalizing, so that no client can start a thread on
/// an empty tree, and no attachment is copied for a command that is about to be refused. Fails
/// with the message of an `OrchestrationDispatchCommandError`.
pub fn reject_commands_during_clone(
    tracker: &ProjectCloneTracker,
    command: &Value,
) -> Result<(), &'static str> {
    let project_id = match command["type"].as_str() {
        Some("thread.create") => &command["projectId"],
        Some("thread.turn.start") => &command["bootstrap"]["createThread"]["projectId"],
        _ => return Ok(()),
    };
    let clone = project_id.as_str().and_then(|id| tracker.get(id));
    refuse_unfinished_clone(clone.map(|clone| clone.phase))
}

/// What [`reject_commands_during_clone`] says of a project whose clone is in `phase`.
pub fn refuse_unfinished_clone(phase: Option<ProjectClonePhase>) -> Result<(), &'static str> {
    match phase {
        None | Some(ProjectClonePhase::Done) => Ok(()),
        Some(ProjectClonePhase::Running) => Err("The repository is still being cloned."),
        Some(ProjectClonePhase::Failed | ProjectClonePhase::Cancelled) => {
            Err("The repository was not cloned. Retry the clone first.")
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::{Semaphore, mpsc};

    use super::*;

    const INITIAL_MILLIS: u128 = 1_767_225_600_000;

    #[derive(Clone)]
    struct ManualClock {
        now: watch::Sender<u128>,
        deadlines: watch::Sender<Vec<u128>>,
    }

    impl ManualClock {
        fn new() -> Self {
            let (now, _) = watch::channel(INITIAL_MILLIS);
            let (deadlines, _) = watch::channel(Vec::new());
            Self { now, deadlines }
        }

        fn now_ms(&self) -> u128 {
            *self.now.borrow()
        }

        fn advance(&self, duration: Duration) {
            let millis = duration.as_millis();
            self.now
                .send_modify(|now| *now = now.saturating_add(millis));
        }

        async fn wait_for_deadline(&self, deadline_ms: u128) {
            let mut deadlines = self.deadlines.subscribe();
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                deadlines.wait_for(|list| list.contains(&deadline_ms)),
            )
            .await
            .expect("timed out waiting for a scheduled sleep")
            .expect("deadline channel closed");
        }
    }

    impl CloneClock for ManualClock {
        fn now_iso(&self) -> String {
            crate::iso::format(self.now_ms() as f64).unwrap_or_default()
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<()> {
            let deadline = self.now_ms().saturating_add(duration.as_millis());
            self.deadlines
                .send_modify(|deadlines| deadlines.push(deadline));
            let mut now = self.now.subscribe();
            Box::pin(async move {
                let _ = now.wait_for(|current| *current >= deadline).await;
            })
        }
    }

    #[derive(Clone)]
    struct Gate(Arc<Semaphore>);

    impl Gate {
        fn new() -> Self {
            Self(Arc::new(Semaphore::new(0)))
        }

        fn open(&self) {
            self.0.add_permits(1);
        }

        async fn wait(&self) {
            self.0
                .acquire()
                .await
                .expect("gate should stay open")
                .forget();
        }
    }

    type PrepareFn = Box<
        dyn Fn(ProjectCloneStartInput) -> BoxFuture<Result<PreparedProjectClone, RepositoryFailure>>
            + Send
            + Sync,
    >;
    type CloneFn = Box<
        dyn Fn(
                CloneRepositoryRequest,
                ProjectCloneProgressCallback,
            )
                -> BoxFuture<Result<CloneRepositoryResult, SourceControlRepositoryError>>
            + Send
            + Sync,
    >;
    type DiscardFn = Box<dyn Fn(String) -> BoxFuture<Result<(), RepositoryFailure>> + Send + Sync>;
    type CreateFn = Box<
        dyn Fn(CreateProjectInput) -> BoxFuture<Result<(), ProjectCloneCreateError>> + Send + Sync,
    >;
    type OnClonedFn = Box<dyn Fn(OnClonedInput) -> BoxFuture<Result<(), String>> + Send + Sync>;

    struct Shared {
        events: Vec<String>,
        created: Vec<CreateProjectInput>,
        cloned: Vec<String>,
        discarded: Vec<String>,
        clone_requests: Vec<CloneRepositoryRequest>,
        cloned_tx: mpsc::UnboundedSender<String>,
    }

    impl Shared {
        fn record_event(&mut self, event: &str) {
            self.events.push(event.to_string());
        }
    }

    fn lock_shared(shared: &Arc<Mutex<Shared>>) -> MutexGuard<'_, Shared> {
        shared.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    struct RecordingRepository {
        prepare: PrepareFn,
        clone: CloneFn,
        discard: DiscardFn,
    }

    impl RecordingRepository {
        fn recording(shared: &Arc<Mutex<Shared>>) -> Self {
            let prepare_shared = Arc::clone(shared);
            let clone_shared = Arc::clone(shared);
            let discard_shared = Arc::clone(shared);
            Self {
                prepare: Box::new(move |input| {
                    let shared = Arc::clone(&prepare_shared);
                    Box::pin(async move {
                        let mut state = lock_shared(&shared);
                        state.record_event("prepare");
                        drop(state);
                        let remote_url = input.remote_url.unwrap_or_default();
                        Ok(PreparedProjectClone {
                            destination_path: input.destination_path,
                            clone_url: remote_url.clone(),
                            remote_url,
                            repository: None,
                        })
                    })
                }),
                clone: Box::new(move |request, _on_progress| {
                    let shared = Arc::clone(&clone_shared);
                    Box::pin(async move {
                        let mut state = lock_shared(&shared);
                        state.clone_requests.push(request.clone());
                        state.record_event("clone");
                        drop(state);
                        Ok(CloneRepositoryResult {
                            cwd: request.destination_path,
                            remote_url: request.remote_url,
                            repository: None,
                        })
                    })
                }),
                discard: Box::new(move |destination_path| {
                    let shared = Arc::clone(&discard_shared);
                    Box::pin(async move {
                        let mut state = lock_shared(&shared);
                        state.discarded.push(destination_path);
                        state.record_event("discard");
                        Ok(())
                    })
                }),
            }
        }
    }

    impl ProjectCloneRepository for RecordingRepository {
        fn prepare_clone(
            &self,
            input: ProjectCloneStartInput,
        ) -> BoxFuture<Result<PreparedProjectClone, RepositoryFailure>> {
            (self.prepare)(input)
        }

        fn clone_repository(
            &self,
            request: CloneRepositoryRequest,
            on_progress: ProjectCloneProgressCallback,
        ) -> BoxFuture<Result<CloneRepositoryResult, SourceControlRepositoryError>> {
            (self.clone)(request, on_progress)
        }

        fn discard_clone(
            &self,
            destination_path: String,
        ) -> BoxFuture<Result<(), RepositoryFailure>> {
            (self.discard)(destination_path)
        }
    }

    struct RecordingHooks {
        create: CreateFn,
        on_cloned: OnClonedFn,
    }

    impl RecordingHooks {
        fn recording(shared: &Arc<Mutex<Shared>>) -> Self {
            let create_shared = Arc::clone(shared);
            let cloned_shared = Arc::clone(shared);
            Self {
                create: Box::new(move |input| {
                    let shared = Arc::clone(&create_shared);
                    Box::pin(async move {
                        let mut state = lock_shared(&shared);
                        state.created.push(input);
                        state.record_event("create");
                        Ok(())
                    })
                }),
                on_cloned: Box::new(move |input| {
                    let shared = Arc::clone(&cloned_shared);
                    Box::pin(async move {
                        let mut state = lock_shared(&shared);
                        state.cloned.push(input.project_id.clone());
                        state.record_event("on_cloned");
                        let _ = state.cloned_tx.send(input.project_id);
                        Ok(())
                    })
                }),
            }
        }
    }

    impl ProjectCloneHooks for RecordingHooks {
        fn create_project(
            &self,
            input: CreateProjectInput,
        ) -> BoxFuture<Result<(), ProjectCloneCreateError>> {
            (self.create)(input)
        }

        fn on_cloned(&self, input: OnClonedInput) -> BoxFuture<Result<(), String>> {
            (self.on_cloned)(input)
        }
    }

    struct Harness {
        tracker: ProjectCloneTracker,
        clock: Arc<ManualClock>,
        shared: Arc<Mutex<Shared>>,
        hooks: Arc<dyn ProjectCloneHooks>,
        subscription: ProjectCloneSubscription,
        latest: Vec<ProjectCloneSnapshot>,
        cloned_rx: mpsc::UnboundedReceiver<String>,
    }

    impl Harness {
        fn new() -> Self {
            Self::build(|_shared, _repository, _hooks| {})
        }

        fn build(
            configure: impl FnOnce(&Arc<Mutex<Shared>>, &mut RecordingRepository, &mut RecordingHooks),
        ) -> Self {
            let (cloned_tx, cloned_rx) = mpsc::unbounded_channel();
            let shared = Arc::new(Mutex::new(Shared {
                events: Vec::new(),
                created: Vec::new(),
                cloned: Vec::new(),
                discarded: Vec::new(),
                clone_requests: Vec::new(),
                cloned_tx,
            }));
            let mut repository = RecordingRepository::recording(&shared);
            let mut hooks = RecordingHooks::recording(&shared);
            configure(&shared, &mut repository, &mut hooks);
            let clock = Arc::new(ManualClock::new());
            let repository: Arc<dyn ProjectCloneRepository> = Arc::new(repository);
            let hooks: Arc<dyn ProjectCloneHooks> = Arc::new(hooks);
            let tracker =
                ProjectCloneTracker::new(repository, clock.clone(), Arc::new(SystemPulseFactory));
            let subscription = tracker.subscribe();
            let latest = subscription.initial().to_vec();
            Self {
                tracker,
                clock,
                shared,
                hooks,
                subscription,
                latest,
                cloned_rx,
            }
        }

        fn hooks(&self) -> Arc<dyn ProjectCloneHooks> {
            Arc::clone(&self.hooks)
        }

        fn events(&self) -> Vec<String> {
            lock_shared(&self.shared).events.clone()
        }

        fn created(&self) -> Vec<CreateProjectInput> {
            lock_shared(&self.shared).created.clone()
        }

        fn cloned(&self) -> Vec<String> {
            lock_shared(&self.shared).cloned.clone()
        }

        fn discarded(&self) -> Vec<String> {
            lock_shared(&self.shared).discarded.clone()
        }

        fn clone_requests(&self) -> Vec<CloneRepositoryRequest> {
            lock_shared(&self.shared).clone_requests.clone()
        }

        async fn wait_snapshot(
            &mut self,
            project_id: &str,
            predicate: impl Fn(&ProjectCloneSnapshot) -> bool,
        ) -> ProjectCloneSnapshot {
            loop {
                if let Some(snapshot) = self
                    .latest
                    .iter()
                    .find(|snapshot| snapshot.project_id == project_id && predicate(snapshot))
                {
                    return snapshot.clone();
                }
                self.latest =
                    tokio::time::timeout(Duration::from_secs(5), self.subscription.recv())
                        .await
                        .expect("timed out waiting for a clone snapshot")
                        .expect("clone subscription closed");
            }
        }

        async fn wait_gone(&mut self, project_id: &str) {
            loop {
                self.latest =
                    tokio::time::timeout(Duration::from_secs(5), self.subscription.recv())
                        .await
                        .expect("timed out waiting for the clone to be forgotten")
                        .expect("clone subscription closed");
                if !self
                    .latest
                    .iter()
                    .any(|snapshot| snapshot.project_id == project_id)
                {
                    return;
                }
            }
        }

        async fn wait_cloned(&mut self) -> String {
            tokio::time::timeout(Duration::from_secs(5), self.cloned_rx.recv())
                .await
                .expect("timed out waiting for on_cloned")
                .expect("cloned channel closed")
        }
    }

    fn start_input(project_id: &str) -> ProjectCloneStartInput {
        ProjectCloneStartInput {
            project_id: project_id.to_string(),
            title: "t3code".to_string(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            provider: None,
            repository: None,
            remote_url: Some("git@github.com:octocat/t3code.git".to_string()),
            destination_path: "/workspace/t3code".to_string(),
            protocol: None,
        }
    }

    fn ok_result(
        request: &CloneRepositoryRequest,
    ) -> Result<CloneRepositoryResult, SourceControlRepositoryError> {
        Ok(CloneRepositoryResult {
            cwd: request.destination_path.clone(),
            remote_url: request.remote_url.clone(),
            repository: None,
        })
    }

    fn unknown_error(detail: &str) -> SourceControlRepositoryError {
        SourceControlRepositoryError {
            provider: "unknown".to_string(),
            operation: "cloneRepository".to_string(),
            detail: detail.to_string(),
        }
    }

    fn progress(
        stage: ProjectCloneStage,
        percent: Option<u8>,
        detail: Option<&str>,
    ) -> ProjectCloneProgress {
        ProjectCloneProgress {
            stage,
            percent,
            detail: detail.map(str::to_string),
        }
    }

    fn never<T: Send + 'static>() -> BoxFuture<T> {
        Box::pin(async move { std::future::pending::<T>().await })
    }

    #[tokio::test]
    async fn creates_the_project_first_and_reports_the_clone_through_the_stream() {
        let release = Gate::new();
        let clone_release = release.clone();
        let mut harness = Harness::build(move |shared, repository, _hooks| {
            let shared = Arc::clone(shared);
            repository.clone = Box::new(move |request, on_progress| {
                let shared = Arc::clone(&shared);
                let release = clone_release.clone();
                Box::pin(async move {
                    {
                        let mut state = lock_shared(&shared);
                        state.clone_requests.push(request.clone());
                        state.record_event("clone");
                    }
                    on_progress(progress(
                        ProjectCloneStage::Receiving,
                        Some(40),
                        Some("1 MiB"),
                    ));
                    release.wait().await;
                    ok_result(&request)
                })
            });
        });

        let hooks = harness.hooks();
        let result = harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        assert_eq!(result.cwd, "/workspace/t3code");
        assert_eq!(
            harness.created(),
            vec![CreateProjectInput {
                project_id: "project-1".to_string(),
                title: "t3code".to_string(),
                workspace_root: "/workspace/t3code".to_string(),
                created_at: "2026-01-01T00:00:00.000Z".to_string(),
            }]
        );

        let running = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Running
                    && snapshot.stage == ProjectCloneStage::Receiving
                    && snapshot.percent == Some(40)
            })
            .await;
        assert_eq!(running.detail.as_deref(), Some("1 MiB"));
        assert!(!running.stalled);

        let events = harness.events();
        let create_index = events
            .iter()
            .position(|event| event == "create")
            .expect("create event");
        let clone_index = events
            .iter()
            .position(|event| event == "clone")
            .expect("clone event");
        assert!(create_index < clone_index);

        release.open();
        assert_eq!(harness.wait_cloned().await, "project-1");
        let done = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(done.percent, Some(100));
        assert_eq!(harness.cloned(), vec!["project-1".to_string()]);

        let deadline = harness.clock.now_ms() + DONE_RETENTION.as_millis();
        harness.clock.wait_for_deadline(deadline).await;
        harness.clock.advance(Duration::from_secs(31));
        harness.wait_gone("project-1").await;
        assert_eq!(harness.tracker.get("project-1"), None);
    }

    #[tokio::test]
    async fn flags_a_clone_stalled_when_git_goes_quiet_and_clears_it_when_git_speaks() {
        let release = Gate::new();
        let resumed = Gate::new();
        let clone_release = release.clone();
        let clone_resumed = resumed.clone();
        let mut harness = Harness::build(move |_shared, repository, _hooks| {
            repository.clone = Box::new(move |request, on_progress| {
                let release = clone_release.clone();
                let resumed = clone_resumed.clone();
                Box::pin(async move {
                    on_progress(progress(
                        ProjectCloneStage::Receiving,
                        Some(24),
                        Some("168.80 MiB | 20.69 MiB/s"),
                    ));
                    resumed.wait().await;
                    on_progress(progress(
                        ProjectCloneStage::Receiving,
                        Some(25),
                        Some("170.00 MiB | 1.00 MiB/s"),
                    ));
                    release.wait().await;
                    ok_result(&request)
                })
            });
        });

        let baseline = harness.clock.now_ms();
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        let started = harness
            .wait_snapshot("project-1", |snapshot| snapshot.percent == Some(24))
            .await;
        assert!(!started.stalled);

        harness
            .clock
            .wait_for_deadline(baseline + STALL_AFTER.as_millis())
            .await;
        harness.clock.advance(Duration::from_secs(19));
        assert_eq!(
            harness
                .tracker
                .get("project-1")
                .map(|snapshot| snapshot.stalled),
            Some(false)
        );
        harness.clock.advance(Duration::from_secs(1));
        let stalled = harness
            .wait_snapshot("project-1", |snapshot| snapshot.stalled)
            .await;
        assert_eq!(stalled.percent, Some(24));

        resumed.open();
        let resumed_snapshot = harness
            .wait_snapshot("project-1", |snapshot| {
                !snapshot.stalled && snapshot.percent == Some(25)
            })
            .await;
        assert_eq!(resumed_snapshot.percent, Some(25));

        let next_deadline = harness.clock.now_ms() + STALL_AFTER.as_millis();
        harness.clock.wait_for_deadline(next_deadline).await;
        harness.clock.advance(Duration::from_secs(20));
        harness
            .wait_snapshot("project-1", |snapshot| snapshot.stalled)
            .await;

        release.open();
        let done = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert!(!done.stalled);
        assert_eq!(harness.wait_cloned().await, "project-1");
    }

    #[tokio::test]
    async fn keeps_a_failed_clone_with_gits_own_explanation_and_retries_it() {
        let protocols: Arc<Mutex<Vec<SourceControlCloneProtocol>>> =
            Arc::new(Mutex::new(Vec::new()));
        let clone_protocols = Arc::clone(&protocols);
        let attempts = Arc::new(AtomicUsize::new(0));
        let clone_attempts = Arc::clone(&attempts);
        let mut harness = Harness::build(move |_shared, repository, _hooks| {
            repository.clone = Box::new(move |request, _on_progress| {
                let protocols = Arc::clone(&clone_protocols);
                let attempt = clone_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    protocols
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(request.protocol);
                    if attempt == 1 {
                        Err(unknown_error("fatal: repository not found"))
                    } else {
                        ok_result(&request)
                    }
                })
            });
        });

        let mut input = start_input("project-1");
        input.protocol = Some(SourceControlCloneProtocol::Ssh);
        let hooks = harness.hooks();
        harness
            .tracker
            .start(input, hooks)
            .await
            .expect("clone should start");
        let failed = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Failed
            })
            .await;
        assert_eq!(failed.error.as_deref(), Some("fatal: repository not found"));

        assert!(harness.tracker.retry("project-1").await.expect("retry"));
        assert_eq!(harness.discarded(), vec!["/workspace/t3code".to_string()]);
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(harness.wait_cloned().await, "project-1");
        assert_eq!(
            *protocols
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
            vec![
                SourceControlCloneProtocol::Ssh,
                SourceControlCloneProtocol::Ssh
            ]
        );
    }

    #[tokio::test]
    async fn clamps_a_long_failure_without_splitting_a_surrogate_pair() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| {
                Box::pin(async move { Err(unknown_error(&format!("{}🚀tail", "e".repeat(998)))) })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        let failed = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Failed
            })
            .await;
        assert_eq!(failed.error, Some(format!("{}…", "e".repeat(998))));
        assert_eq!(
            clamp_utf16(
                &format!("{}🚀tail", "d".repeat(198)),
                PROJECT_CLONE_DETAIL_MAX_LENGTH
            ),
            format!("{}…", "d".repeat(198))
        );
    }

    #[tokio::test]
    async fn cancel_interrupts_the_clone_and_removes_the_partial_checkout() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| never());
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Running
            })
            .await;

        assert!(harness.tracker.cancel("project-1").await);
        assert_eq!(
            harness
                .tracker
                .get("project-1")
                .map(|snapshot| snapshot.phase),
            Some(ProjectClonePhase::Cancelled)
        );
        assert_eq!(harness.discarded(), vec!["/workspace/t3code".to_string()]);
        assert!(!harness.tracker.cancel("project-1").await);
        assert!(harness.tracker.retry("project-1").await.expect("retry"));
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Running
                    && snapshot.stage == ProjectCloneStage::Connecting
            })
            .await;
        harness.tracker.discard("project-1").await;
    }

    #[tokio::test]
    async fn a_cancel_that_lands_after_git_finished_keeps_the_checkout() {
        let gate = Gate::new();
        let gate_hook = gate.clone();
        let mut harness = Harness::build(move |shared, _repository, hooks| {
            let shared = Arc::clone(shared);
            hooks.on_cloned = Box::new(move |input| {
                let gate = gate_hook.clone();
                let shared = Arc::clone(&shared);
                Box::pin(async move {
                    {
                        let mut state = lock_shared(&shared);
                        state.cloned.push(input.project_id.clone());
                        let _ = state.cloned_tx.send(input.project_id);
                    }
                    gate.wait().await;
                    Ok(())
                })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        assert_eq!(harness.wait_cloned().await, "project-1");

        assert!(!harness.tracker.cancel("project-1").await);
        assert!(harness.discarded().is_empty());
        gate.open();
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
    }

    #[tokio::test]
    async fn a_cancel_that_git_beats_to_the_end_succeeds_and_keeps_the_checkout() {
        let (cloning, finish) = (Gate::new(), Gate::new());
        let gates = (cloning.clone(), finish.clone());
        let harness = Harness::build(move |_shared, repository, _hooks| {
            repository.clone = Box::new(move |request, _on_progress| {
                let (cloning, finish) = gates.clone();
                Box::pin(async move {
                    cloning.open();
                    finish.wait().await;
                    ok_result(&request)
                })
            });
        });
        let started = harness
            .tracker
            .start(start_input("project-1"), harness.hooks());
        started.await.expect("clone should start");
        cloning.wait().await;

        // Wakes git before the cancel is sent.
        finish.open();
        assert!(harness.tracker.cancel("project-1").await);
        assert_eq!(harness.discarded(), Vec::<String>::new());
        let phase = harness.tracker.get("project-1").map(|clone| clone.phase);
        assert_eq!(phase, Some(ProjectClonePhase::Done));
    }

    #[tokio::test]
    async fn a_failed_hook_fails_the_clone_and_a_retry_only_runs_the_hook_again() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let mut harness = Harness::build(move |_shared, _repository, hooks| {
            hooks.on_cloned = Box::new(move |_input| {
                let attempt = counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if attempt < 2 {
                        Err("The project could not be updated.".to_string())
                    } else {
                        Ok(())
                    }
                })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        let failed = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase != ProjectClonePhase::Running
            })
            .await;
        assert_eq!(failed.phase, ProjectClonePhase::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("The project could not be updated.")
        );

        assert_eq!(harness.tracker.retry("project-1").await, Ok(true));
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Failed && snapshot.sequence > failed.sequence
            })
            .await;
        assert_eq!(harness.tracker.retry("project-1").await, Ok(true));
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(harness.clone_requests().len(), 1);
        assert!(harness.discarded().is_empty());
    }

    #[tokio::test]
    async fn discarding_a_clone_whose_hook_failed_leaves_the_checkout_on_disk() {
        let mut harness = Harness::build(|_shared, _repository, hooks| {
            hooks.on_cloned = Box::new(|_input| {
                Box::pin(async { Err("The project could not be updated.".to_string()) })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Failed
            })
            .await;
        harness.tracker.discard("project-1").await;
        assert_eq!(harness.tracker.get("project-1"), None);
        assert!(harness.discarded().is_empty());
    }

    #[tokio::test]
    async fn hands_git_the_credential_bearing_url_while_snapshots_carry_the_redacted_one() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.prepare = Box::new(|input| {
                Box::pin(async move {
                    Ok(PreparedProjectClone {
                        destination_path: input.destination_path,
                        remote_url: "https://github.com/octocat/t3code.git".to_string(),
                        clone_url: "https://user:s3cret@github.com/octocat/t3code.git".to_string(),
                        repository: None,
                    })
                })
            });
        });
        let hooks = harness.hooks();
        let result = harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        let done = harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(harness.wait_cloned().await, "project-1");
        assert_eq!(result.remote_url, "https://github.com/octocat/t3code.git");
        assert_eq!(done.remote_url, "https://github.com/octocat/t3code.git");
        assert_eq!(
            harness.clone_requests()[0].remote_url,
            "https://user:s3cret@github.com/octocat/t3code.git"
        );
    }

    #[tokio::test]
    async fn discard_forgets_a_projects_clone_when_the_project_is_deleted() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| never());
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Running
            })
            .await;
        harness.tracker.discard("project-1").await;
        assert_eq!(harness.tracker.get("project-1"), None);
        assert_eq!(harness.discarded(), vec!["/workspace/t3code".to_string()]);
    }

    #[tokio::test]
    async fn releases_the_claim_when_project_creation_fails() {
        let calls = Arc::new(AtomicUsize::new(0));
        let create_calls = Arc::clone(&calls);
        let mut harness = Harness::build(move |_shared, _repository, hooks| {
            hooks.create = Box::new(move |_input| {
                let call = create_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if call == 0 {
                        Err(ProjectCloneCreateError::Other(
                            "workspace root exists".to_string(),
                        ))
                    } else {
                        Ok(())
                    }
                })
            });
        });
        let hooks = harness.hooks();
        let error = harness
            .tracker
            .start(start_input("project-1"), Arc::clone(&hooks))
            .await
            .expect_err("first create should fail");
        assert!(matches!(
            error,
            ProjectCloneStartError::Dispatch(ref message) if message.contains("workspace root exists")
        ));
        assert_eq!(harness.tracker.get("project-1"), None);

        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("second start should succeed");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(harness.wait_cloned().await, "project-1");
    }

    #[tokio::test]
    async fn clones_for_the_project_that_already_owns_the_empty_destination() {
        let mut harness = Harness::build(|_shared, _repository, hooks| {
            hooks.create = Box::new(|_input| {
                Box::pin(async move {
                    Err(ProjectCloneCreateError::Conflict {
                        conflicting_project_id: "project-stranded".to_string(),
                    })
                })
            });
        });
        let hooks = harness.hooks();
        let result = harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("conflict should move the claim");
        assert_eq!(result.project_id, "project-stranded");
        let done = harness
            .wait_snapshot("project-stranded", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(harness.wait_cloned().await, "project-stranded");
        assert_eq!(done.project_id, "project-stranded");
        assert_eq!(done.destination_path, "/workspace/t3code");
        assert_eq!(harness.cloned(), vec!["project-stranded".to_string()]);
        assert_eq!(harness.tracker.get("project-1"), None);
    }

    #[tokio::test]
    async fn a_fresh_clone_into_a_failed_clones_destination_supersedes_it() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let clone_attempts = Arc::clone(&attempts);
        let mut harness = Harness::build(move |_shared, repository, hooks| {
            repository.clone = Box::new(move |request, _on_progress| {
                let attempt = clone_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    if attempt == 1 {
                        Err(unknown_error("fatal: repository not found"))
                    } else {
                        ok_result(&request)
                    }
                })
            });
            hooks.create = Box::new(|input| {
                Box::pin(async move {
                    if input.project_id == "project-2" {
                        Err(ProjectCloneCreateError::Conflict {
                            conflicting_project_id: "project-1".to_string(),
                        })
                    } else {
                        Ok(())
                    }
                })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), Arc::clone(&hooks))
            .await
            .expect("first start");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Failed
            })
            .await;

        let result = harness
            .tracker
            .start(start_input("project-2"), hooks)
            .await
            .expect("fresh clone should supersede the failed one");
        assert_eq!(result.project_id, "project-1");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Done
            })
            .await;
        assert_eq!(harness.wait_cloned().await, "project-1");
        assert_eq!(harness.tracker.get("project-2"), None);
        assert_eq!(harness.cloned(), vec!["project-1".to_string()]);
    }

    #[tokio::test]
    async fn refuses_a_second_clone_into_a_destination_that_is_still_cloning() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| never());
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), Arc::clone(&hooks))
            .await
            .expect("first start");
        harness
            .wait_snapshot("project-1", |snapshot| {
                snapshot.phase == ProjectClonePhase::Running
            })
            .await;

        let error = harness
            .tracker
            .start(start_input("project-2"), hooks)
            .await
            .expect_err("second clone should be refused");
        assert!(matches!(
            error,
            ProjectCloneStartError::Repository(ref repository)
                if repository.error.detail.contains("already in progress")
        ));
        assert_eq!(
            harness
                .tracker
                .get("project-1")
                .map(|snapshot| snapshot.phase),
            Some(ProjectClonePhase::Running)
        );
    }

    #[tokio::test]
    async fn does_not_create_a_project_when_the_clone_cannot_be_prepared() {
        let harness = Harness::build(|_shared, repository, _hooks| {
            repository.prepare = Box::new(|_input| {
                Box::pin(async move {
                    Err(unknown_error("Destination path already exists and is not empty.").into())
                })
            });
        });
        let hooks = harness.hooks();
        let error = harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect_err("prepare should fail");
        assert!(matches!(
            error,
            ProjectCloneStartError::Repository(ref repository)
                if repository.error.detail.contains("not empty")
        ));
        assert!(harness.created().is_empty());
        assert_eq!(harness.tracker.get("project-1"), None);
    }

    fn expected_progress(
        stage: ProjectCloneStage,
        percent: Option<u8>,
        detail: Option<&str>,
    ) -> Option<ProjectCloneProgress> {
        Some(ProjectCloneProgress {
            stage,
            percent,
            detail: detail.map(str::to_string),
        })
    }

    #[test]
    fn parses_gits_transfer_counters_and_ignores_other_output() {
        assert_eq!(
            progress_from_git_output(
                "Receiving objects:  45% (4500/10000), 12.30 MiB | 5.00 MiB/s"
            ),
            expected_progress(
                ProjectCloneStage::Receiving,
                Some(45),
                Some("12.30 MiB | 5.00 MiB/s")
            )
        );
        assert_eq!(
            progress_from_git_output(
                "Receiving objects: 100% (5/5), 40.00 MiB | 1.40 MiB/s, done."
            ),
            expected_progress(
                ProjectCloneStage::Receiving,
                Some(100),
                Some("40.00 MiB | 1.40 MiB/s")
            )
        );
        assert_eq!(
            progress_from_git_output("Resolving deltas: 100% (700/700), done."),
            expected_progress(ProjectCloneStage::Resolving, Some(100), None)
        );
        assert_eq!(
            progress_from_git_output("remote: Compressing objects:  12% (3/25)"),
            expected_progress(ProjectCloneStage::Counting, Some(12), None)
        );
        assert_eq!(
            progress_from_git_output("Updating files:  78% (2104/2700)"),
            expected_progress(ProjectCloneStage::Checkout, Some(78), None)
        );
        assert_eq!(
            progress_from_git_output("Filtering content:  66% (2/3), 11.92 MiB | 1009.00 KiB/s"),
            expected_progress(
                ProjectCloneStage::Checkout,
                Some(66),
                Some("11.92 MiB | 1009.00 KiB/s")
            )
        );
        assert_eq!(
            progress_from_git_output("remote: Enumerating objects: 10, done."),
            expected_progress(ProjectCloneStage::Counting, None, None)
        );
        assert_eq!(progress_from_git_output("Cloning into 't3code'..."), None);
        assert_eq!(
            progress_from_git_output("fatal: repository not found"),
            None
        );
    }

    #[tokio::test]
    async fn publishes_snapshots_with_increasing_sequence_numbers() {
        // A subscriber only keeps the newest list, so git goes on once each one was read.
        let read = Gate::new();
        let was_read = read.clone();
        let mut harness = Harness::build(move |_shared, repository, _hooks| {
            repository.clone = Box::new(move |request, on_progress| {
                let read = was_read.clone();
                Box::pin(async move {
                    for percent in [10, 20] {
                        read.wait().await;
                        on_progress(progress(ProjectCloneStage::Receiving, Some(percent), None));
                    }
                    read.wait().await;
                    ok_result(&request)
                })
            });
        });
        let hooks = harness.hooks();
        harness
            .tracker
            .start(start_input("project-1"), hooks)
            .await
            .expect("clone should start");

        let mut snapshots = Vec::new();
        loop {
            let list = tokio::time::timeout(Duration::from_secs(5), harness.subscription.recv())
                .await
                .expect("timed out waiting for snapshots")
                .expect("clone subscription closed");
            harness.latest = list;
            let Some(snapshot) = harness
                .latest
                .iter()
                .find(|snapshot| snapshot.project_id == "project-1")
            else {
                continue;
            };
            snapshots.push(snapshot.clone());
            read.open();
            if snapshot.phase == ProjectClonePhase::Done {
                break;
            }
        }

        let sequences: Vec<u64> = snapshots.iter().map(|snapshot| snapshot.sequence).collect();
        assert_eq!(sequences, vec![1, 2, 3, 4]);
        assert_eq!(snapshots[0].phase, ProjectClonePhase::Running);
        assert_eq!(snapshots[0].stage, ProjectCloneStage::Connecting);
        assert_eq!(snapshots[1].percent, Some(10));
        assert_eq!(snapshots[2].percent, Some(20));
        assert_eq!(snapshots[3].phase, ProjectClonePhase::Done);
        assert_eq!(snapshots[3].percent, Some(100));
    }

    #[tokio::test]
    async fn a_start_whose_client_left_still_clones_for_its_project() {
        let (entered, release) = (Gate::new(), Gate::new());
        let (creating, created) = (entered.clone(), release.clone());
        let mut harness = Harness::build(move |_shared, _repository, hooks| {
            hooks.create = Box::new(move |_input| {
                let (creating, created) = (creating.clone(), created.clone());
                Box::pin(async move {
                    creating.open();
                    created.wait().await;
                    Ok(())
                })
            });
        });
        tokio::select! {
            _ = harness.tracker.start(start_input("project-1"), harness.hooks()) => {
                panic!("the project was not created yet")
            }
            () = entered.wait() => {}
        }
        release.open();
        assert_eq!(harness.wait_cloned().await, "project-1");
        let done = harness
            .wait_snapshot("project-1", |snapshot| snapshot.phase.is_terminal())
            .await;
        assert_eq!(done.phase, ProjectClonePhase::Done);
    }

    #[tokio::test]
    async fn a_start_whose_client_left_releases_a_claim_without_a_project() {
        let (entered, release) = (Gate::new(), Gate::new());
        let (creating, refused) = (entered.clone(), release.clone());
        let mut harness = Harness::build(move |_shared, _repository, hooks| {
            hooks.create = Box::new(move |_input| {
                let (creating, refused) = (creating.clone(), refused.clone());
                Box::pin(async move {
                    creating.open();
                    refused.wait().await;
                    Err(ProjectCloneCreateError::Other("no project".to_string()))
                })
            });
        });
        tokio::select! {
            _ = harness.tracker.start(start_input("project-1"), harness.hooks()) => {
                panic!("the project was not refused yet")
            }
            () = entered.wait() => {}
        }
        assert!(harness.tracker.get("project-1").is_some());
        release.open();
        harness.wait_gone("project-1").await;
        assert_eq!(harness.events(), ["prepare"]);
    }

    #[tokio::test]
    async fn a_cancel_whose_client_left_still_removes_the_partial_checkout() {
        let (entered, release) = (Gate::new(), Gate::new());
        let (discarding, discard) = (entered.clone(), release.clone());
        let harness = Harness::build(move |shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| never());
            let shared = Arc::clone(shared);
            repository.discard = Box::new(move |path| {
                let (discarding, discard) = (discarding.clone(), discard.clone());
                let shared = Arc::clone(&shared);
                Box::pin(async move {
                    discarding.open();
                    discard.wait().await;
                    lock_shared(&shared).discarded.push(path);
                    Ok(())
                })
            });
        });
        let started = harness
            .tracker
            .start(start_input("project-1"), harness.hooks());
        started.await.expect("clone should start");
        tokio::select! {
            _ = harness.tracker.cancel("project-1") => panic!("nothing was discarded yet"),
            () = entered.wait() => {}
        }
        // A retry waits for the cancel to end, although nobody else does.
        let mut retry = Box::pin(harness.tracker.retry("project-1"));
        assert!(futures::poll!(&mut retry).is_pending());
        release.open();
        release.open();
        assert!(retry.await.expect("retry"));
        assert_eq!(
            harness.discarded(),
            ["/workspace/t3code", "/workspace/t3code"]
        );
    }

    #[tokio::test]
    async fn a_slow_subscriber_sees_the_clones_there_were_and_then_the_newest_list() {
        let release = Gate::new();
        let clone_release = release.clone();
        let mut harness = Harness::build(move |_shared, repository, _hooks| {
            repository.clone = Box::new(move |_request, on_progress| {
                let release = clone_release.clone();
                Box::pin(async move {
                    release.wait().await;
                    for percent in 1..=50 {
                        on_progress(progress(ProjectCloneStage::Receiving, Some(percent), None));
                    }
                    never().await
                })
            });
        });
        let started = harness
            .tracker
            .start(start_input("project-1"), harness.hooks());
        started.await.expect("clone should start");

        let mut late = harness.tracker.subscribe();
        assert_eq!(late.initial().len(), 1);
        assert_eq!(late.initial()[0].percent, None);
        assert!(futures::poll!(Box::pin(late.recv())).is_pending());
        release.open();
        harness
            .wait_snapshot("project-1", |snapshot| snapshot.percent == Some(50))
            .await;
        let newest = late.recv().await.expect("the tracker is there");
        assert_eq!(newest[0].percent, Some(50));
        assert!(futures::poll!(Box::pin(late.recv())).is_pending());
    }

    #[tokio::test]
    async fn a_clone_that_failed_is_not_marked_stalled_afterwards() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|_request, _on_progress| {
                Box::pin(async { Err(unknown_error("no network")) })
            });
        });
        let started = harness
            .tracker
            .start(start_input("project-1"), harness.hooks());
        started.await.expect("clone should start");
        let failed = harness
            .wait_snapshot("project-1", |snapshot| snapshot.phase.is_terminal())
            .await;
        harness.clock.advance(STALL_AFTER);
        tokio::task::yield_now().await;
        assert_eq!(harness.tracker.get("project-1"), Some(failed));
    }

    #[tokio::test]
    async fn close_stops_every_running_clone_and_keeps_the_others() {
        let harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|request, _on_progress| {
                if request.destination_path.ends_with("done") {
                    return Box::pin(async move { ok_result(&request) });
                }
                never()
            });
        });
        for name in ["one", "two", "done"] {
            let mut input = start_input(name);
            input.destination_path = format!("/workspace/{name}");
            let started = harness.tracker.start(input, harness.hooks());
            started.await.expect("clone should start");
        }
        let mut harness = harness;
        assert_eq!(harness.wait_cloned().await, "done");
        harness.tracker.close().await;
        let phase = |id: &str| harness.tracker.get(id).map(|snapshot| snapshot.phase);
        assert_eq!(phase("one"), Some(ProjectClonePhase::Cancelled));
        assert_eq!(phase("two"), Some(ProjectClonePhase::Cancelled));
        assert_eq!(phase("done"), Some(ProjectClonePhase::Done));
        // What a stopped clone wrote is left for the next start.
        assert_eq!(harness.discarded(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_clone_whose_project_is_created_during_close_is_cancelled() {
        let (creating, created) = (Gate::new(), Gate::new());
        let gates = (creating.clone(), created.clone());
        let harness = Harness::build(move |_shared, _repository, hooks| {
            hooks.create = Box::new(move |_input| {
                let (creating, created) = gates.clone();
                Box::pin(async move {
                    creating.open();
                    created.wait().await;
                    Ok(())
                })
            });
        });
        let start = harness
            .tracker
            .start(start_input("project-1"), harness.hooks());
        let close = async {
            creating.wait().await;
            harness.tracker.close().await;
            created.open();
        };
        let (started, ()) = tokio::join!(start, close);
        started.expect("the project was created");
        let phase = harness.tracker.get("project-1").map(|clone| clone.phase);
        assert_eq!(phase, Some(ProjectClonePhase::Cancelled));
        assert_eq!(harness.clone_requests(), Vec::new());
    }

    #[tokio::test]
    async fn refuses_threads_until_the_repository_is_there() {
        let mut harness = Harness::build(|_shared, repository, _hooks| {
            repository.clone = Box::new(|request, _on_progress| {
                if request.destination_path.ends_with("done") {
                    return Box::pin(async move { ok_result(&request) });
                }
                never()
            });
        });
        for name in ["running", "cancelled", "done"] {
            let mut input = start_input(name);
            input.destination_path = format!("/workspace/{name}");
            let started = harness.tracker.start(input, harness.hooks());
            started.await.expect("clone should start");
        }
        assert!(harness.tracker.cancel("cancelled").await);
        assert_eq!(harness.wait_cloned().await, "done");
        harness
            .wait_snapshot("done", |snapshot| snapshot.phase == ProjectClonePhase::Done)
            .await;

        let check = |command: Value| reject_commands_during_clone(&harness.tracker, &command);
        for (project_id, expected) in [
            ("running", Err("The repository is still being cloned.")),
            (
                "cancelled",
                Err("The repository was not cloned. Retry the clone first."),
            ),
            ("done", Ok(())),
            ("unknown", Ok(())),
        ] {
            let create = json!({ "type": "thread.create", "projectId": project_id });
            assert_eq!(check(create), expected, "{project_id}");
            let bootstrap = json!({ "createThread": { "projectId": project_id } });
            let turn = json!({ "type": "thread.turn.start", "bootstrap": bootstrap });
            assert_eq!(check(turn), expected, "{project_id}");
        }
        for command in [
            json!({ "type": "thread.turn.start", "projectId": "running" }),
            json!({ "type": "thread.turn.start", "bootstrap": null }),
            json!({ "type": "thread.create" }),
            json!({ "type": "project.delete", "projectId": "running" }),
        ] {
            assert_eq!(check(command), Ok(()));
        }
    }

    #[test]
    fn debug_output_hides_the_credentials_of_a_clone_url() {
        let url = "https://octocat:s3cret@github.com/octocat/t3code.git?token=s3cret";
        let mut input = start_input("project-1");
        input.remote_url = Some(url.to_string());
        let prepared = PreparedProjectClone {
            destination_path: "/workspace/t3code".to_string(),
            remote_url: redact_remote_url(url),
            clone_url: url.to_string(),
            repository: None,
        };
        let request = CloneRepositoryRequest {
            remote_url: url.to_string(),
            destination_path: "/workspace/t3code".to_string(),
            protocol: SourceControlCloneProtocol::Auto,
        };
        for text in [
            format!("{input:?}"),
            format!("{prepared:?}"),
            format!("{request:?}"),
        ] {
            assert!(!text.contains("s3cret"), "{text}");
            assert!(
                text.contains("https://github.com/octocat/t3code.git"),
                "{text}"
            );
        }
    }
}
