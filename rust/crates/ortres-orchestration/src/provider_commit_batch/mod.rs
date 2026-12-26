#![allow(dead_code)]
#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::stream::{BoxStream, StreamExt};
use serde_json::Value;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub type BoxError = Arc<dyn std::error::Error + Send + Sync>;
pub type ProcessFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>> + Send + Sync>;
pub type AfterFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<bool, BoxError>> + Send>> + Send + Sync>;
pub type CanBatchFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<bool, BoxError>> + Send>> + Send + Sync>;
type WorkFuture = Pin<Box<dyn Future<Output = Result<(), CommitBatchError>> + Send>>;
type WorkFn = Arc<dyn Fn() -> WorkFuture + Send + Sync>;
type CommitFn = Arc<dyn Fn(WorkFn) -> WorkFuture + Send + Sync>;
type IsolateFn = Arc<dyn Fn(WorkFn) -> WorkFuture + Send + Sync>;
type IsViewedFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

const MAX_EVENTS: usize = 64;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_HOLD_NANOS: u64 = 100_000_000;
const STARVATION_MILLIS: u64 = 30_000;
const MAX_QUEUED: usize = 4 * MAX_EVENTS;

tokio::task_local! {
    static CURRENT_WORKER: bool;
}

pub fn encode_queue(value: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBooleanConfig {
    pub key: String,
    pub value: String,
}

impl std::fmt::Display for InvalidBooleanConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Invalid boolean value for {}: '{}'",
            self.key, self.value
        )
    }
}

impl std::error::Error for InvalidBooleanConfig {}

/// Reads the variable as Effect's `Config.Boolean` does: exact words, and an empty value is a
/// missing one.
fn parse_enabled_env(var: Option<&str>) -> Result<bool, InvalidBooleanConfig> {
    match var {
        None | Some("" | "true" | "yes" | "on" | "1" | "y") => Ok(true),
        Some("false" | "no" | "off" | "0" | "n") => Ok(false),
        Some(value) => Err(InvalidBooleanConfig {
            key: "ORTRES_PROVIDER_COMMIT_BATCHING".to_string(),
            value: value.to_string(),
        }),
    }
}

pub fn enabled() -> Result<bool, InvalidBooleanConfig> {
    let var = std::env::var("ORTRES_PROVIDER_COMMIT_BATCHING").ok();
    parse_enabled_env(var.as_deref())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Snapshot {
    NodeUpdated { id: String, thread_id: String },
    MessageUpdated { id: String, thread_id: String },
    TurnItemUpdated { id: String, thread_id: String },
    PlanUpdated { id: String, thread_id: String },
}

fn entity(event: &Value) -> Option<(&str, &Value)> {
    let kind = event.get("type")?.as_str()?;
    let (type_name, field) = match kind {
        "node.updated" => ("node.updated", "node"),
        "message.updated" => ("message.updated", "message"),
        "turn_item.updated" => ("turn_item.updated", "turnItem"),
        "plan.updated" => ("plan.updated", "plan"),
        _ => return None,
    };
    Some((type_name, event.get(field)?))
}

pub fn is_snapshot(event: &Value) -> bool {
    entity(event).is_some()
}

pub fn snapshot_entity(event: &Value) -> Option<(String, String)> {
    let (type_name, entity) = entity(event)?;
    let id = entity.get("id")?.as_str()?;
    let thread_id = entity.get("threadId")?.as_str()?;
    Some((format!("{type_name}:{id}"), thread_id.to_string()))
}

fn snapshot_of(event: &Value) -> Option<Snapshot> {
    let (type_name, entity) = entity(event)?;
    let id = entity.get("id")?.as_str()?.to_string();
    let thread_id = entity.get("threadId")?.as_str()?.to_string();
    match type_name {
        "node.updated" => Some(Snapshot::NodeUpdated { id, thread_id }),
        "message.updated" => Some(Snapshot::MessageUpdated { id, thread_id }),
        "turn_item.updated" => Some(Snapshot::TurnItemUpdated { id, thread_id }),
        "plan.updated" => Some(Snapshot::PlanUpdated { id, thread_id }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPriority {
    pub thread_id: String,
    pub delegated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitBatchError {
    pub cause: String,
}

impl fmt::Display for CommitBatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.cause)
    }
}

impl std::error::Error for CommitBatchError {}

pub fn is_commit_batch_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<CommitBatchError>().is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InterruptError;

impl fmt::Display for InterruptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Effect.interrupt")
    }
}

impl std::error::Error for InterruptError {}

pub(crate) fn interrupt_error() -> BoxError {
    Arc::new(InterruptError)
}

/// `Cause.hasInterruptsOnly`, for an error of [`ProviderCommitBatch::consume`].
pub fn is_interrupt_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<InterruptError>().is_some()
}

fn boxed_message(message: impl Into<String>) -> BoxError {
    Arc::new(CommitBatchError {
        cause: message.into(),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct StreamState {
    id: u64,
    owner_active: AtomicBool,
    priority: Option<StreamPriority>,
    jobs: Mutex<Vec<Arc<Job>>>,
    unsettled: AtomicUsize,
    served_at: AtomicU64,
    finishing: AtomicBool,
}

impl StreamState {
    /// Puts this stream's queued snapshots first in its tier: what follows waits for them.
    fn finish_queued(&self) {
        if self.unsettled.load(Ordering::SeqCst) > 0 {
            self.finishing.store(true, Ordering::SeqCst);
        }
    }
}

struct Job {
    id: u64,
    stream: Arc<StreamState>,
    queued: AtomicBool,
    key: String,
    thread_id: String,
    queued_at: Instant,
    bytes: usize,
    event: Value,
    process: ProcessFn,
    permit: Mutex<Option<OwnedSemaphorePermit>>,
    reply: Mutex<Option<oneshot::Sender<Result<bool, BoxError>>>>,
    settled_tx: watch::Sender<bool>,
    settled_flag: AtomicBool,
    own_failure: Mutex<Option<BoxError>>,
}

impl Job {
    async fn wait_settled(&self) {
        if self.settled_flag.load(Ordering::SeqCst) {
            return;
        }
        let mut receiver = self.settled_tx.subscribe();
        loop {
            if *receiver.borrow_and_update() || self.settled_flag.load(Ordering::SeqCst) {
                return;
            }
            if receiver.changed().await.is_err() {
                if self.settled_flag.load(Ordering::SeqCst) {
                    return;
                }
                std::future::pending::<()>().await;
            }
        }
    }
}

#[derive(Clone)]
struct Unit {
    job: Arc<Job>,
    superseded: Vec<Arc<Job>>,
}

struct Batch {
    units: Vec<Unit>,
    reason: &'static str,
    dequeued: usize,
}

fn coalesce(jobs: &[Arc<Job>]) -> Vec<Unit> {
    let mut first_seen: HashMap<String, usize> = HashMap::new();
    for (index, job) in jobs.iter().enumerate() {
        if !first_seen.contains_key(&job.key) {
            first_seen.insert(job.key.clone(), index);
        }
    }
    let mut survivor: Vec<usize> = (0..jobs.len()).collect();
    let mut next_of_key: HashMap<String, usize> = HashMap::new();
    for index in (0..jobs.len()).rev() {
        let job = &jobs[index];
        let next = next_of_key.get(&job.key).copied();
        next_of_key.insert(job.key.clone(), index);
        let Some(next) = next else {
            continue;
        };
        let mut replaced = true;
        let mut between = index + 1;
        while replaced && between < next {
            if first_seen[&jobs[between].key] > index {
                replaced = false;
            }
            between += 1;
        }
        if replaced {
            survivor[index] = survivor[next];
        }
    }
    let mut superseded: HashMap<usize, Vec<Arc<Job>>> = HashMap::new();
    for (index, job) in jobs.iter().enumerate() {
        let kept = survivor[index];
        if kept != index {
            superseded.entry(kept).or_default().push(job.clone());
        }
    }
    let mut result = Vec::new();
    for (index, job) in jobs.iter().enumerate() {
        if survivor[index] == index {
            result.push(Unit {
                job: job.clone(),
                superseded: superseded.remove(&index).unwrap_or_default(),
            });
        }
    }
    result
}

struct CoordinatorState {
    streams: BTreeMap<u64, Arc<StreamState>>,
    pending: BTreeMap<u64, Arc<Job>>,
    servings: u64,
    waiting_writes: BTreeMap<u64, HashSet<u64>>,
    next_wait_id: u64,
}

struct Inner {
    commit: CommitFn,
    enabled: bool,
    isolate: Option<IsolateFn>,
    is_viewed: IsViewedFn,
    state: Mutex<CoordinatorState>,
    wake: Notify,
    backlog: Arc<Semaphore>,
    closed: AtomicBool,
    next_stream_id: AtomicU64,
    next_job_id: AtomicU64,
}

impl Inner {
    fn release_job(&self, job: &Arc<Job>) {
        let removed = {
            let mut state = lock(&self.state);
            state.pending.remove(&job.id).is_some()
        };
        if removed {
            job.stream.unsettled.fetch_sub(1, Ordering::SeqCst);
        }
        let permit = lock(&job.permit).take();
        drop(permit);
    }

    fn mark_settled(&self, job: &Arc<Job>) {
        job.settled_flag.store(true, Ordering::SeqCst);
        let _ = job.settled_tx.send(true);
    }

    fn send_result(&self, job: &Arc<Job>, result: Result<bool, BoxError>) {
        if result.is_err() {
            job.stream.owner_active.store(false, Ordering::SeqCst);
        }
        let sender = lock(&job.reply).take();
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
        self.mark_settled(job);
    }

    fn settle_job(&self, job: &Arc<Job>, result: Result<bool, BoxError>) {
        self.release_job(job);
        job.queued.store(false, Ordering::SeqCst);
        self.send_result(job, result);
    }

    fn skip_job(&self, job: &Arc<Job>, failure: Option<BoxError>) {
        match failure {
            Some(error) => self.settle_job(job, Err(error)),
            None => self.settle_job(job, Ok(false)),
        }
    }

    fn cancel_job(&self, job: &Arc<Job>) {
        self.release_job(job);
        job.queued.store(false, Ordering::SeqCst);
        self.send_result(job, Err(interrupt_error()));
    }

    fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake.notify_one();
        let jobs: Vec<Arc<Job>> = {
            let mut state = lock(&self.state);
            let pending = std::mem::take(&mut state.pending);
            for stream in state.streams.values() {
                lock(&stream.jobs).clear();
                stream.unsettled.store(0, Ordering::SeqCst);
            }
            state.waiting_writes.clear();
            pending.into_values().collect()
        };
        for job in jobs {
            let permit = lock(&job.permit).take();
            drop(permit);
            job.queued.store(false, Ordering::SeqCst);
            self.send_result(&job, Err(interrupt_error()));
        }
    }
}

pub struct ProviderCommitBatch {
    inner: Arc<Inner>,
    handles: Arc<AtomicUsize>,
}

impl Clone for ProviderCommitBatch {
    fn clone(&self) -> Self {
        self.handles.fetch_add(1, Ordering::SeqCst);
        ProviderCommitBatch {
            inner: self.inner.clone(),
            handles: self.handles.clone(),
        }
    }
}

impl Drop for ProviderCommitBatch {
    fn drop(&mut self) {
        if self.handles.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.inner.shutdown();
        }
    }
}

impl ProviderCommitBatch {
    fn new(
        commit: CommitFn,
        enabled: bool,
        isolate: Option<IsolateFn>,
        is_viewed: Option<IsViewedFn>,
    ) -> Self {
        let inner = Arc::new(Inner {
            commit,
            enabled,
            isolate,
            is_viewed: is_viewed.unwrap_or_else(|| Arc::new(|_| false)),
            state: Mutex::new(CoordinatorState {
                streams: BTreeMap::new(),
                pending: BTreeMap::new(),
                servings: 0,
                waiting_writes: BTreeMap::new(),
                next_wait_id: 0,
            }),
            wake: Notify::new(),
            backlog: Arc::new(Semaphore::new(MAX_QUEUED)),
            closed: AtomicBool::new(false),
            next_stream_id: AtomicU64::new(1),
            next_job_id: AtomicU64::new(1),
        });
        if enabled {
            let worker_inner = inner.clone();
            tokio::spawn(worker_loop(worker_inner));
        }
        ProviderCommitBatch {
            inner,
            handles: Arc::new(AtomicUsize::new(1)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn consume(
        &self,
        source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> Result<(), BoxError> {
        if !self.inner.enabled {
            let mut source = source;
            while let Some(item) = source.next().await {
                let event = item?;
                process(event).await?;
                if after().await? {
                    return Ok(());
                }
            }
            return Ok(());
        }
        let stream = Arc::new(StreamState {
            id: self.inner.next_stream_id.fetch_add(1, Ordering::SeqCst),
            owner_active: AtomicBool::new(true),
            priority,
            jobs: Mutex::new(Vec::new()),
            unsettled: AtomicUsize::new(0),
            served_at: AtomicU64::new(0),
            finishing: AtomicBool::new(false),
        });
        lock(&self.inner.state)
            .streams
            .insert(stream.id, stream.clone());

        let (sender, mut receiver) = tokio::sync::mpsc::channel::<Record>(MAX_EVENTS);
        let inner_for_source = self.inner.clone();
        let stream_for_source = stream.clone();
        let process_for_source = process.clone();
        let can_batch_for_source = can_batch.clone();
        let stage1: JoinHandle<()> = tokio::spawn(async move {
            let mut resume: Option<oneshot::Receiver<()>> = None;
            let mut source = source;
            loop {
                if let Some(waiter) = resume.take() {
                    let _ = waiter.await;
                }
                let next = source.next().await;
                let record = match next {
                    None => {
                        stream_for_source.finish_queued();
                        Record::End
                    }
                    Some(Err(error)) => {
                        stream_for_source.finish_queued();
                        Record::Failure { error }
                    }
                    Some(Ok(event)) => {
                        let snapshot = if is_snapshot(&event) {
                            match (can_batch_for_source)().await {
                                Ok(value) if value => Some(event.clone()),
                                Ok(_) => None,
                                Err(error) => {
                                    let _ = sender.send(Record::Failure { error }).await;
                                    break;
                                }
                            }
                        } else {
                            None
                        };
                        if let Some(snapshot) = snapshot {
                            match prepare_snapshot(
                                &inner_for_source,
                                &stream_for_source,
                                &process_for_source,
                                snapshot,
                            )
                            .await
                            {
                                Ok(reply) => Record::Snapshot { reply },
                                Err(error) => {
                                    let _ = sender.send(Record::Failure { error }).await;
                                    break;
                                }
                            }
                        } else {
                            stream_for_source.finish_queued();
                            let (processed_tx, processed_rx) = oneshot::channel();
                            resume = Some(processed_rx);
                            Record::Control {
                                event,
                                processed: processed_tx,
                            }
                        }
                    }
                };
                let is_end = matches!(record, Record::End | Record::Failure { .. });
                if sender.send(record).await.is_err() {
                    break;
                }
                if is_end {
                    break;
                }
            }
        });
        let mut guard = ConsumeGuard {
            inner: self.inner.clone(),
            stream: stream.clone(),
            stage1: Some(stage1),
        };
        let result = loop {
            let record = match receiver.recv().await {
                Some(record) => record,
                None => break Err(interrupt_error()),
            };
            match record {
                Record::Snapshot { reply } => match reply.await {
                    Ok(Ok(_end)) => continue,
                    Ok(Err(error)) => break Err(error),
                    Err(_) => break Err(interrupt_error()),
                },
                Record::Control { event, processed } => {
                    stream.finishing.store(false, Ordering::SeqCst);
                    let processed_result = async {
                        process(event).await?;
                        let stop = after().await?;
                        Ok::<bool, BoxError>(stop)
                    }
                    .await;
                    let _ = processed.send(());
                    match processed_result {
                        Ok(true) => {
                            stream.owner_active.store(false, Ordering::SeqCst);
                            break Ok(());
                        }
                        Ok(false) => continue,
                        Err(error) => break Err(error),
                    }
                }
                Record::End => break Ok(()),
                Record::Failure { error } => break Err(error),
            }
        };
        guard.cleanup();
        result
    }

    pub async fn barrier<T, F>(
        &self,
        effect: F,
        thread_ids: Option<Vec<String>>,
    ) -> Result<T, BoxError>
    where
        T: Send,
        F: Future<Output = Result<T, BoxError>> + Send,
    {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(interrupt_error());
        }
        if !self.inner.enabled || CURRENT_WORKER.try_with(|value| *value).unwrap_or(false) {
            return effect.await;
        }
        let (wait_id, jobs) = {
            let mut state = lock(&self.inner.state);
            let wait_id = state.next_wait_id;
            state.next_wait_id += 1;
            let mut ids = HashSet::new();
            let mut jobs = Vec::new();
            for job in state.pending.values() {
                let matches = thread_ids
                    .as_ref()
                    .is_none_or(|wanted| wanted.iter().any(|id| id == &job.thread_id));
                if matches {
                    ids.insert(job.id);
                    jobs.push(job.clone());
                }
            }
            state.waiting_writes.insert(wait_id, ids);
            (wait_id, jobs)
        };
        let _guard = BarrierGuard {
            inner: self.inner.clone(),
            wait_id,
        };
        for job in jobs {
            job.wait_settled().await;
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(interrupt_error());
        }
        effect.await
    }
}

struct BarrierGuard {
    inner: Arc<Inner>,
    wait_id: u64,
}

impl Drop for BarrierGuard {
    fn drop(&mut self) {
        lock(&self.inner.state).waiting_writes.remove(&self.wait_id);
    }
}

struct ConsumeGuard {
    inner: Arc<Inner>,
    stream: Arc<StreamState>,
    stage1: Option<JoinHandle<()>>,
}

impl ConsumeGuard {
    fn cleanup(&mut self) {
        self.stream.owner_active.store(false, Ordering::SeqCst);
        if let Some(handle) = self.stage1.take() {
            handle.abort();
        }
        let jobs = {
            let mut state = lock(&self.inner.state);
            state.streams.remove(&self.stream.id);
            std::mem::take(&mut *lock(&self.stream.jobs))
        };
        for job in jobs {
            self.inner.cancel_job(&job);
        }
    }
}

impl Drop for ConsumeGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

enum Record {
    Snapshot {
        reply: oneshot::Receiver<Result<bool, BoxError>>,
    },
    Control {
        event: Value,
        processed: oneshot::Sender<()>,
    },
    End,
    Failure {
        error: BoxError,
    },
}

async fn prepare_snapshot(
    inner: &Arc<Inner>,
    stream: &Arc<StreamState>,
    process: &ProcessFn,
    event: Value,
) -> Result<oneshot::Receiver<Result<bool, BoxError>>, BoxError> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err(interrupt_error());
    }
    let permit = inner
        .backlog
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| interrupt_error())?;
    if inner.closed.load(Ordering::SeqCst) {
        drop(permit);
        return Err(interrupt_error());
    }
    let encoded = encode_queue(&event).map_err(|error| Arc::new(error) as BoxError)?;
    let bytes = encoded.len();
    let (entity_key, thread_id) = snapshot_entity(&event).ok_or_else(interrupt_error)?;
    let (reply_tx, reply_rx) = oneshot::channel();
    let (settled_tx, _) = watch::channel(false);
    let job = Arc::new(Job {
        id: inner.next_job_id.fetch_add(1, Ordering::SeqCst),
        stream: stream.clone(),
        queued: AtomicBool::new(true),
        key: entity_key,
        thread_id,
        queued_at: Instant::now(),
        bytes,
        event,
        process: process.clone(),
        permit: Mutex::new(Some(permit)),
        reply: Mutex::new(Some(reply_tx)),
        settled_tx,
        settled_flag: AtomicBool::new(false),
        own_failure: Mutex::new(None),
    });
    {
        let mut state = lock(&inner.state);
        // Aborting this task does not stop it before its next await, so its consumer may have
        // removed the stream already. No worker would ever take a job added after that.
        let removed = !state.streams.contains_key(&stream.id);
        if removed || inner.closed.load(Ordering::SeqCst) {
            drop(state);
            inner.cancel_job(&job);
            return Ok(reply_rx);
        }
        state.pending.insert(job.id, job.clone());
        lock(&stream.jobs).push(job);
        stream.unsettled.fetch_add(1, Ordering::SeqCst);
    }
    inner.wake.notify_one();
    Ok(reply_rx)
}

fn rank(stream: &Arc<StreamState>, now: Instant, is_viewed: &IsViewedFn) -> (u8, u8, u64) {
    let tier: u8 = match &stream.priority {
        None => 1,
        Some(priority) if is_viewed(&priority.thread_id) => 0,
        Some(priority) if priority.delegated => 2,
        Some(_) => 1,
    };
    let jobs = lock(&stream.jobs);
    let starved = jobs.first().is_some_and(|job| {
        now.duration_since(job.queued_at).as_millis() as u64 >= STARVATION_MILLIS
    });
    drop(jobs);
    let tier = if starved { tier.min(1) } else { tier };
    let finishing = if stream.finishing.load(Ordering::SeqCst) {
        0
    } else {
        1
    };
    (tier, finishing, stream.served_at.load(Ordering::SeqCst))
}

fn next_batch(inner: &Inner, state: &mut CoordinatorState, now: Instant) -> Option<Batch> {
    let mut ready: Vec<(Arc<StreamState>, (u8, u8, u64))> = Vec::new();
    for stream in state.streams.values() {
        let has_jobs = !lock(&stream.jobs).is_empty();
        if has_jobs {
            ready.push((stream.clone(), rank(stream, now, &inner.is_viewed)));
        }
    }
    if ready.is_empty() {
        return None;
    }
    ready.sort_by_key(|left| left.1);
    let mut units: Vec<Unit> = Vec::new();
    let mut bytes = 0usize;
    let mut dequeued = 0usize;
    let mut reason = "ready";
    for (stream, _) in ready {
        let mut take = 0usize;
        {
            let jobs = lock(&stream.jobs);
            while take < jobs.len() && take < MAX_EVENTS.saturating_sub(units.len()) {
                let next = jobs[take].bytes;
                if (!units.is_empty() || take > 0) && bytes + next > MAX_BYTES {
                    break;
                }
                bytes += next;
                take += 1;
            }
            if take < jobs.len() {
                reason = "limit";
            }
        }
        if take == 0 {
            break;
        }
        let taken = {
            let mut jobs = lock(&stream.jobs);
            jobs.drain(0..take).collect::<Vec<_>>()
        };
        for job in &taken {
            job.queued.store(false, Ordering::SeqCst);
            let permit = lock(&job.permit).take();
            drop(permit);
        }
        dequeued += take;
        units.extend(coalesce(&taken));
        state.servings += 1;
        stream.served_at.store(state.servings, Ordering::SeqCst);
        if units.len() >= MAX_EVENTS || bytes >= MAX_BYTES {
            break;
        }
    }
    Some(Batch {
        units,
        reason,
        dequeued,
    })
}

async fn worker_loop(inner: Arc<Inner>) {
    loop {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        let batch = {
            let mut state = lock(&inner.state);
            next_batch(&inner, &mut state, Instant::now())
        };
        let Some(batch) = batch else {
            inner.wake.notified().await;
            tokio::task::yield_now().await;
            continue;
        };
        let _ = batch.dequeued;
        let mut units = batch.units;
        let reason = batch.reason;
        while !units.is_empty() {
            let taken = commit_prefix(inner.clone(), &units, reason).await;
            if taken == 0 {
                break;
            }
            units = units[taken..].to_vec();
            tokio::task::yield_now().await;
        }
    }
}

async fn execute_job(job: &Arc<Job>) -> Result<(), CommitBatchError> {
    match (job.process)(job.event.clone()).await {
        Ok(()) => Ok(()),
        Err(raw) => {
            *lock(&job.own_failure) = Some(raw.clone());
            Err(CommitBatchError {
                cause: raw.to_string(),
            })
        }
    }
}

struct WorkRun {
    outcomes: HashMap<u64, Result<(), CommitBatchError>>,
    taken: usize,
}

async fn run_work(
    inner: Arc<Inner>,
    units: Vec<Unit>,
    run: Arc<Mutex<WorkRun>>,
) -> Result<(), CommitBatchError> {
    {
        let mut run = lock(&run);
        run.outcomes.clear();
        run.taken = 0;
    }
    let started_at = Instant::now();
    for (index, unit) in units.iter().enumerate() {
        let taken = lock(&run).taken;
        if taken > 0 {
            let waiting = {
                let state = lock(&inner.state);
                !state.waiting_writes.is_empty()
                    && state.waiting_writes.values().any(|jobs| {
                        units[taken..].iter().all(|unit| {
                            !jobs.contains(&unit.job.id)
                                && unit.superseded.iter().all(|job| !jobs.contains(&job.id))
                        })
                    })
            };
            if waiting && started_at.elapsed().as_nanos() as u64 >= MAX_HOLD_NANOS {
                return Ok(());
            }
        }
        let next_taken = {
            let mut run = lock(&run);
            run.taken += 1;
            run.taken
        };
        if !unit.job.stream.owner_active.load(Ordering::SeqCst) {
            inner.cancel_job(&unit.job);
            for replaced in &unit.superseded {
                inner.cancel_job(replaced);
            }
            let _ = next_taken;
            continue;
        }
        let result = if units.len() > 1 {
            let isolate = inner.isolate.clone();
            let job = unit.job.clone();
            let work_job: WorkFn = Arc::new(move || {
                let job = job.clone();
                Box::pin(async move { execute_job(&job).await })
            });
            match isolate {
                Some(isolate) => isolate(work_job).await,
                None => work_job().await,
            }
        } else {
            execute_job(&unit.job).await
        };
        if result.is_err() {
            unit.job.stream.owner_active.store(false, Ordering::SeqCst);
        }
        lock(&run).outcomes.insert(unit.job.id, result.clone());
        if result.is_err() && units.len() == 1 {
            return result;
        }
        let _ = index;
    }
    Ok(())
}

async fn commit_prefix(inner: Arc<Inner>, units: &[Unit], _reason: &'static str) -> usize {
    let run = Arc::new(Mutex::new(WorkRun {
        outcomes: HashMap::new(),
        taken: 0,
    }));
    let work_units = units.to_vec();
    let work_inner = inner.clone();
    let work_run = run.clone();
    let work: WorkFn = Arc::new(move || {
        let units = work_units.clone();
        let inner = work_inner.clone();
        let run = work_run.clone();
        Box::pin(async move { run_work(inner, units, run).await })
    });
    let commit_inner = inner.clone();
    let commit_future = CURRENT_WORKER.scope(true, {
        let work = work.clone();
        async move { (commit_inner.commit)(work).await }
    });
    let exit = commit_future.await;
    let (outcomes, taken) = {
        let run = lock(&run);
        (run.outcomes.clone(), run.taken)
    };
    let committed: Vec<Unit> = if taken == 0 {
        units.to_vec()
    } else {
        units[..taken.min(units.len())].to_vec()
    };
    for unit in &committed {
        let outcome = outcomes.get(&unit.job.id).cloned().unwrap_or(Ok(()));
        let (failure, preserve_own) = match (&exit, &outcome) {
            (Ok(()), Ok(())) => (None, false),
            (Ok(()), Err(error)) => (Some(boxed_error(error)), true),
            (Err(exit_error), Err(outcome_error)) if exit_error == outcome_error => {
                (Some(boxed_error(exit_error)), true)
            }
            (Err(exit_error), _) => (Some(boxed_error(exit_error)), false),
        };
        if let Some(error) = failure {
            let own_failure = lock(&unit.job.own_failure).take();
            let own_failure = own_failure.filter(|_| preserve_own);
            let final_error = own_failure.unwrap_or_else(|| error.clone());
            inner.settle_job(&unit.job, Err(final_error));
            for replaced in &unit.superseded {
                inner.skip_job(replaced, Some(error.clone()));
            }
        } else {
            inner.settle_job(&unit.job, Ok(false));
            for replaced in &unit.superseded {
                inner.skip_job(replaced, None);
            }
        }
    }
    tokio::task::yield_now().await;
    committed.len()
}

fn boxed_error(error: &CommitBatchError) -> BoxError {
    Arc::new(error.clone())
}

pub fn make(
    commit: CommitFn,
    enabled: bool,
    isolate: Option<IsolateFn>,
    is_viewed: Option<IsViewedFn>,
) -> ProviderCommitBatch {
    ProviderCommitBatch::new(commit, enabled, isolate, is_viewed)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::watch;

    type BeforeCommit = Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), CommitBatchError>> + Send>>
            + Send
            + Sync,
    >;

    fn err(message: &str) -> BoxError {
        boxed_message(message)
    }

    fn after_bool(value: bool) -> AfterFn {
        Arc::new(move || Box::pin(async move { Ok(value) }))
    }

    fn can_batch_true() -> CanBatchFn {
        Arc::new(|| Box::pin(async { Ok(true) }))
    }

    fn no_before() -> BeforeCommit {
        Arc::new(|| Box::pin(async { Ok(()) }))
    }

    fn event(index: i64) -> Value {
        event_with_text(index, &format!("delta:{index}"))
    }

    fn event_with_text(index: i64, text: &str) -> Value {
        json!({
            "type": "message.updated",
            "driver": "codex",
            "message": {
                "id": format!("message:{index}"),
                "threadId": "single-thread",
                "runId": null,
                "nodeId": null,
                "createdBy": "agent",
                "creationSource": "provider",
                "role": "assistant",
                "text": text,
                "attachments": [],
                "streaming": true,
                "createdAt": "2026-11-03T00:00:00Z",
                "updatedAt": "2026-11-03T00:00:00Z"
            }
        })
    }

    fn snapshot(id: &str, text: &str, thread_id: &str) -> Value {
        let mut value = event(0);
        value["message"]["id"] = json!(id);
        value["message"]["text"] = json!(text);
        value["message"]["threadId"] = json!(thread_id);
        value
    }

    fn control() -> Value {
        json!({
            "type": "background_work.updated",
            "driver": "codex",
            "providerTurnId": "turn",
            "pending": false
        })
    }

    struct TestQueue<T> {
        items: Arc<Mutex<VecDeque<T>>>,
        notify: Arc<Notify>,
    }

    impl<T> Clone for TestQueue<T> {
        fn clone(&self) -> Self {
            Self {
                items: self.items.clone(),
                notify: self.notify.clone(),
            }
        }
    }

    impl<T> TestQueue<T> {
        fn new() -> Self {
            Self {
                items: Arc::new(Mutex::new(VecDeque::new())),
                notify: Arc::new(Notify::new()),
            }
        }

        fn offer(&self, item: T) {
            self.items.lock().unwrap().push_back(item);
            self.notify.notify_one();
        }

        fn try_take(&self) -> Option<T> {
            self.items.lock().unwrap().pop_front()
        }

        fn size(&self) -> usize {
            self.items.lock().unwrap().len()
        }

        fn take_all(&self) -> Vec<T> {
            let mut items = self.items.lock().unwrap();
            items.drain(..).collect()
        }
    }

    impl<T> TestQueue<T>
    where
        T: Send + 'static,
    {
        async fn take(&self) -> T {
            loop {
                let notified = self.notify.notified();
                if let Some(item) = self.try_take() {
                    return item;
                }
                notified.await;
            }
        }

        async fn take_n(&self, count: usize) -> Vec<T> {
            let mut result = Vec::new();
            for _ in 0..count {
                result.push(self.take().await);
            }
            result
        }
    }

    fn queue_stream(queue: TestQueue<Value>) -> BoxStream<'static, Result<Value, BoxError>> {
        Box::pin(futures::stream::unfold(queue, |queue| async move {
            let item = queue.take().await;
            Some((Ok(item), queue))
        }))
    }

    fn tapped_queue_stream(
        queue: TestQueue<Value>,
        pulled: TestQueue<Value>,
    ) -> BoxStream<'static, Result<Value, BoxError>> {
        Box::pin(futures::stream::unfold(
            (queue, pulled),
            |(queue, pulled)| async move {
                let item = queue.take().await;
                pulled.offer(item.clone());
                Some((Ok(item), (queue, pulled)))
            },
        ))
    }

    fn values_stream(values: Vec<Value>) -> BoxStream<'static, Result<Value, BoxError>> {
        Box::pin(futures::stream::iter(values.into_iter().map(Ok)))
    }

    fn never_stream() -> BoxStream<'static, Result<Value, BoxError>> {
        Box::pin(futures::stream::pending())
    }

    fn concat_streams(
        first: BoxStream<'static, Result<Value, BoxError>>,
        second: BoxStream<'static, Result<Value, BoxError>>,
    ) -> BoxStream<'static, Result<Value, BoxError>> {
        Box::pin(first.chain(second))
    }

    #[derive(Clone)]
    struct Deferred<T: Clone> {
        tx: Arc<watch::Sender<Option<T>>>,
    }

    impl<T: Clone> Deferred<T> {
        fn new() -> Self {
            let (tx, _) = watch::channel(None);
            Self { tx: Arc::new(tx) }
        }

        fn succeed(&self, value: T) {
            self.tx.send_replace(Some(value));
        }

        fn is_done(&self) -> bool {
            self.tx.borrow().is_some()
        }

        async fn wait(&self) -> T {
            let mut rx = self.tx.subscribe();
            loop {
                if let Some(value) = rx.borrow_and_update().clone() {
                    return value;
                }
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    /// Fails a test that waits for ever: the paused clock jumps to the limit once nothing runs.
    async fn in_time(test: impl Future<Output = ()>) {
        let limit = Duration::from_secs(24 * 60 * 60);
        tokio::time::timeout(limit, test)
            .await
            .expect("the test hangs");
    }

    async fn tick() {
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
    }

    #[derive(Clone)]
    struct Recorder {
        coordinator: ProviderCommitBatch,
        output: TestQueue<Vec<Value>>,
        process: ProcessFn,
    }

    fn record_batches(
        before_commit: Option<BeforeCommit>,
        is_viewed: Option<IsViewedFn>,
    ) -> Recorder {
        let output = TestQueue::<Vec<Value>>::new();
        let current = Arc::new(Mutex::new(Vec::<Value>::new()));
        let before = before_commit.unwrap_or_else(no_before);
        let commit_output = output.clone();
        let commit_current = current.clone();
        let commit: CommitFn = Arc::new(move |work| {
            let before = before.clone();
            let current = commit_current.clone();
            let output = commit_output.clone();
            Box::pin(async move {
                before().await?;
                current.lock().unwrap().clear();
                work().await?;
                let batch = {
                    let mut current = current.lock().unwrap();
                    std::mem::take(&mut *current)
                };
                if !batch.is_empty() {
                    output.offer(batch);
                }
                Ok(())
            })
        });
        let process_output = output.clone();
        let process_current = current.clone();
        let process: ProcessFn = Arc::new(move |raw: Value| {
            let output = process_output.clone();
            let current = process_current.clone();
            Box::pin(async move {
                if raw.get("type").and_then(Value::as_str) == Some("background_work.updated") {
                    output.offer(vec![raw]);
                } else {
                    current.lock().unwrap().push(raw);
                }
                Ok(())
            })
        });
        let coordinator = make(commit, true, None, is_viewed);
        Recorder {
            coordinator,
            output,
            process,
        }
    }

    fn spawn_consume(
        coordinator: &ProviderCommitBatch,
        source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> JoinHandle<Result<(), BoxError>> {
        let coordinator = coordinator.clone();
        tokio::spawn(async move {
            coordinator
                .consume(source, process, after, can_batch, priority)
                .await
        })
    }

    fn collect_process(seen: Arc<Mutex<Vec<Value>>>) -> ProcessFn {
        Arc::new(move |raw: Value| {
            let seen = seen.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(raw);
                Ok(())
            })
        })
    }

    fn block_first_commit() -> (Deferred<()>, Deferred<()>, BeforeCommit) {
        let started = Deferred::new();
        let release = Deferred::new();
        let first = Arc::new(AtomicBool::new(true));
        let started_for_block = started.clone();
        let release_for_block = release.clone();
        let block: BeforeCommit = Arc::new(move || {
            let started = started_for_block.clone();
            let release = release_for_block.clone();
            let first = first.clone();
            Box::pin(async move {
                if first.swap(false, Ordering::SeqCst) {
                    started.succeed(());
                    release.wait().await;
                }
                Ok(())
            })
        });
        (started, release, block)
    }

    #[tokio::test(start_paused = true)]
    async fn publishes_preceding_snapshots_before_a_control() {
        in_time(async {
            let recorder = record_batches(None, None);
            let input = TestQueue::<Value>::new();
            let consumer = spawn_consume(
                &recorder.coordinator,
                queue_stream(input.clone()),
                recorder.process.clone(),
                after_bool(true),
                can_batch_true(),
                None,
            );
            input.offer(event(1));
            assert_eq!(recorder.output.take().await, vec![event(1)]);
            input.offer(event(2));
            input.offer(control());
            assert_eq!(recorder.output.take().await, vec![event(2)]);
            assert_eq!(recorder.output.take().await, vec![control()]);
            assert!(consumer.await.unwrap().is_ok());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn publishes_isolated_snapshots_without_advancing_the_clock() {
        in_time(async {
            let recorder = record_batches(None, None);
            let input = TestQueue::<Value>::new();
            let pulled = TestQueue::<Value>::new();
            let consumer = spawn_consume(
                &recorder.coordinator,
                tapped_queue_stream(input.clone(), pulled.clone()),
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                None,
            );
            for raw in [event(1), event(2)] {
                input.offer(raw.clone());
                assert_eq!(pulled.take().await, raw);
                tick().await;
                let published = recorder.output.try_take().expect("published");
                assert_eq!(published, vec![raw]);
            }
            consumer.abort();
        })
        .await;
    }

    async fn run_bounds_workload(events: Vec<Value>) {
        let recorder = record_batches(None, None);
        let pulled = Deferred::<()>::new();
        let arrivals = Arc::new(AtomicUsize::new(0));
        let total = events.len();
        let tap_pulled = pulled.clone();
        let tap_arrivals = arrivals.clone();
        let source = Box::pin(futures::stream::iter(events.clone()).map(move |value| {
            let count = tap_arrivals.fetch_add(1, Ordering::SeqCst) + 1;
            if count == total {
                tap_pulled.succeed(());
            }
            Ok(value)
        }));
        let consumer = spawn_consume(
            &recorder.coordinator,
            source,
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        pulled.wait().await;
        tick().await;
        recorder
            .coordinator
            .barrier(async { Ok::<_, BoxError>(()) }, None)
            .await
            .unwrap();
        assert!(consumer.await.unwrap().is_ok());
        let batches = recorder.output.take_all();
        assert!(batches.iter().all(|batch| batch.len() <= 64));
        if events.len() == 129 {
            assert!(batches.iter().any(|batch| batch.len() > 1));
        }
        assert!(batches.iter().all(|batch| {
            batch.len() == 1
                || batch
                    .iter()
                    .map(|raw| encode_queue(raw).unwrap().len())
                    .sum::<usize>()
                    <= 1024 * 1024
        }));
        let flat: Vec<Value> = batches.into_iter().flatten().collect();
        assert_eq!(flat, events);
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_transactions_by_count_and_bytes_including_the_final_partial_group() {
        in_time(async {
            run_bounds_workload((0..129).map(event).collect()).await;
            run_bounds_workload(vec![
                event(0),
                event_with_text(1, &"x".repeat(1024 * 1024)),
                event(2),
            ])
            .await;
            run_bounds_workload(vec![
                event_with_text(0, &"x".repeat(600_000)),
                event_with_text(1, &"y".repeat(600_000)),
                event(2),
            ])
            .await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_updates_immediate_and_ordered_when_batching_is_disabled() {
        in_time(async {
            let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
            let called = Arc::new(AtomicBool::new(false));
            let commit_called = called.clone();
            let commit: CommitFn = Arc::new(move |_work| {
                let called = commit_called.clone();
                Box::pin(async move {
                    called.store(true, Ordering::SeqCst);
                    Ok(())
                })
            });
            let coordinator = make(commit, false, None, None);
            coordinator
                .consume(
                    values_stream(vec![event(1), control(), event(2)]),
                    collect_process(seen.clone()),
                    after_bool(false),
                    can_batch_true(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(*seen.lock().unwrap(), vec![event(1), control(), event(2)]);
            assert!(!called.load(Ordering::SeqCst));
        })
        .await;
    }

    async fn run_shared_bounded(streams: usize, updates: usize) {
        let recorder = record_batches(None, None);
        let inputs: Vec<TestQueue<Value>> = (0..streams).map(|_| TestQueue::new()).collect();
        let pulled = Deferred::<()>::new();
        let arrivals = Arc::new(AtomicUsize::new(0));
        let total = streams * updates;
        let mut consumers = Vec::new();
        for input in &inputs {
            let tap_pulled = pulled.clone();
            let tap_arrivals = arrivals.clone();
            let source = Box::pin(futures::stream::unfold(input.clone(), move |queue| {
                let pulled = tap_pulled.clone();
                let arrivals = tap_arrivals.clone();
                async move {
                    let item = queue.take().await;
                    if arrivals.fetch_add(1, Ordering::SeqCst) + 1 == total {
                        pulled.succeed(());
                    }
                    Some((Ok(item), queue))
                }
            }));
            consumers.push(spawn_consume(
                &recorder.coordinator,
                source,
                recorder.process.clone(),
                after_bool(true),
                can_batch_true(),
                None,
            ));
        }
        for n in 0..updates {
            for (stream, input) in inputs.iter().enumerate() {
                input.offer(event((stream * updates + n) as i64));
            }
        }
        pulled.wait().await;
        tick().await;
        recorder
            .coordinator
            .barrier(async { Ok::<_, BoxError>(()) }, None)
            .await
            .unwrap();
        let mut batches = Vec::new();
        let mut count = 0;
        while count < total {
            let batch = recorder.output.take().await;
            count += batch.len();
            batches.push(batch);
        }
        let lengths: Vec<usize> = batches.iter().map(|batch| batch.len()).collect();
        assert_eq!(lengths, if total > 64 { vec![64, 36] } else { vec![10] });
        let texts: HashSet<String> = batches
            .iter()
            .flatten()
            .filter_map(|raw| {
                if raw.get("type").and_then(Value::as_str) == Some("message.updated") {
                    raw["message"]["text"].as_str().map(str::to_owned)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(texts.len(), total);
        for input in &inputs {
            input.offer(control());
        }
        for consumer in consumers {
            assert!(consumer.await.unwrap().is_ok());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shares_bounded_transactions_across_1_streams_with_10_updates_each() {
        in_time(async {
            run_shared_bounded(1, 10).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn shares_bounded_transactions_across_10_streams_with_1_updates_each() {
        in_time(async {
            run_shared_bounded(10, 1).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn shares_bounded_transactions_across_10_streams_with_10_updates_each() {
        in_time(async {
            run_shared_bounded(10, 10).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn does_not_hold_the_shared_worker_while_one_consumer_checks_background_work() {
        in_time(async {
            let checking = Deferred::<()>::new();
            let release = Deferred::<()>::new();
            let commit: CommitFn = Arc::new(|work| work());
            let coordinator = make(commit, true, None, None);
            let after_checking = checking.clone();
            let after_release = release.clone();
            let after: AfterFn = Arc::new(move || {
                let checking = after_checking.clone();
                let release = after_release.clone();
                Box::pin(async move {
                    checking.succeed(());
                    release.wait().await;
                    Ok(true)
                })
            });
            let consumer = spawn_consume(
                &coordinator,
                values_stream(vec![control()]),
                Arc::new(|_| Box::pin(async { Ok(()) })),
                after,
                can_batch_true(),
                None,
            );
            checking.wait().await;
            assert_eq!(
                coordinator
                    .barrier(
                        async { Ok::<_, BoxError>("another run can commit".to_string()) },
                        None
                    )
                    .await
                    .unwrap(),
                "another run can commit"
            );
            release.succeed(());
            assert!(consumer.await.unwrap().is_ok());
        })
        .await;
    }

    async fn run_failure_isolation(mode: &str) {
        let commit: CommitFn = if mode == "commit" {
            Arc::new(|work| {
                Box::pin(async move {
                    work().await?;
                    Err(CommitBatchError {
                        cause: "COMMIT failed".to_string(),
                    })
                })
            })
        } else {
            Arc::new(|work| work())
        };
        let coordinator = make(commit, true, None, None);
        let inputs: Vec<TestQueue<Value>> = (0..2).map(|_| TestQueue::new()).collect();
        let mut consumers = Vec::new();
        for (index, input) in inputs.iter().enumerate() {
            let fail = mode == "job" && index == 1;
            let process: ProcessFn = Arc::new(move |_raw: Value| {
                Box::pin(async move {
                    if fail {
                        Err(err("invalid update"))
                    } else {
                        Ok(())
                    }
                })
            });
            consumers.push(spawn_consume(
                &coordinator,
                queue_stream(input.clone()),
                process,
                after_bool(true),
                can_batch_true(),
                None,
            ));
        }
        for input in &inputs {
            input.offer(event(0));
        }
        tick().await;
        coordinator
            .barrier(async { Ok::<_, BoxError>(()) }, None)
            .await
            .unwrap();
        let mut consumers = consumers.into_iter();
        let consumer0 = consumers.next().unwrap();
        let consumer1 = consumers.next().unwrap();
        assert!(consumer1.await.unwrap().is_err());
        if mode == "commit" {
            assert!(consumer0.await.unwrap().is_err());
        } else {
            assert!(!consumer0.is_finished());
            inputs[0].offer(control());
            assert!(consumer0.await.unwrap().is_ok());
        }
        assert_eq!(
            coordinator
                .barrier(async { Ok::<_, BoxError>("recovered".to_string()) }, None)
                .await
                .unwrap(),
            "recovered"
        );
        assert!(
            coordinator
                .barrier(async { Err::<(), BoxError>(err("original error")) }, None)
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn isolates_a_job_failure_at_its_transaction_boundary() {
        in_time(async {
            run_failure_isolation("job").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn isolates_a_commit_failure_at_its_transaction_boundary() {
        in_time(async {
            run_failure_isolation("commit").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_a_transaction_failure_when_rolling_back_one_failed_snapshot() {
        in_time(async {
            let transaction_error = CommitBatchError {
                cause: "ROLLBACK failed".to_string(),
            };
            let mapped = transaction_error.clone();
            let commit: CommitFn = Arc::new(move |work| {
                let mapped = mapped.clone();
                Box::pin(async move {
                    work().await.map_err(|_| mapped)?;
                    Ok(())
                })
            });
            let coordinator = make(commit, true, None, None);
            let result = coordinator
                .consume(
                    concat_streams(values_stream(vec![event(1)]), never_stream()),
                    Arc::new(|_| Box::pin(async { Err(err("invalid snapshot")) })),
                    after_bool(false),
                    can_batch_true(),
                    None,
                )
                .await;
            let error = result.expect_err("must fail");
            assert!(is_commit_batch_error(error.as_ref()));
            let commit_error = error.downcast_ref::<CommitBatchError>().unwrap();
            assert_eq!(commit_error, &transaction_error);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn allows_a_command_holding_the_thread_lock_to_commit_while_a_provider_control_waits_for_it()
     {
        in_time(async {
            let coordinator = ProviderCommitBatch::new(Arc::new(|work| work()), true, None, None);
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            let held = Deferred::<()>::new();
            let waiting = Deferred::<()>::new();
            let committed = Deferred::<()>::new();
            let command_lock = lock.clone();
            let command_held = held.clone();
            let command_waiting = waiting.clone();
            let command_committed = committed.clone();
            let command_coordinator = coordinator.clone();
            let command = tokio::spawn(async move {
                let guard = command_lock.lock().await;
                command_held.succeed(());
                command_waiting.wait().await;
                command_coordinator
                    .barrier(
                        async move {
                            command_committed.succeed(());
                            Ok::<_, BoxError>(())
                        },
                        None,
                    )
                    .await
                    .unwrap();
                drop(guard);
            });
            held.wait().await;
            let process_lock = lock.clone();
            let process_waiting = waiting.clone();
            let process: ProcessFn = Arc::new(move |_raw: Value| {
                let lock = process_lock.clone();
                let waiting = process_waiting.clone();
                Box::pin(async move {
                    waiting.succeed(());
                    let _guard = lock.lock().await;
                    Ok(())
                })
            });
            let consumer = spawn_consume(
                &coordinator,
                values_stream(vec![control()]),
                process,
                after_bool(true),
                can_batch_true(),
                None,
            );
            waiting.wait().await;
            tick().await;
            assert!(committed.is_done());
            command.await.unwrap();
            assert!(consumer.await.unwrap().is_ok());
        })
        .await;
    }

    async fn run_busy_writer_cancellation(cancel: bool) {
        let started = Deferred::<()>::new();
        let release = Deferred::<()>::new();
        let first = Arc::new(AtomicBool::new(true));
        let block_started = started.clone();
        let block_release = release.clone();
        let before: BeforeCommit = Arc::new(move || {
            let started = block_started.clone();
            let release = block_release.clone();
            let first = first.clone();
            Box::pin(async move {
                if !first.swap(false, Ordering::SeqCst) {
                    return Ok(());
                }
                started.succeed(());
                release.wait().await;
                Ok(())
            })
        });
        let recorder = record_batches(Some(before), None);
        let leading = spawn_consume(
            &recorder.coordinator,
            values_stream(vec![event(-1)]),
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        started.wait().await;
        let pulled = Deferred::<()>::new();
        let arrivals = Arc::new(AtomicUsize::new(0));
        let mut consumers = Vec::new();
        for index in 0..10 {
            let tap_pulled = pulled.clone();
            let tap_arrivals = arrivals.clone();
            let source = Box::pin(
                futures::stream::iter(vec![event(index)])
                    .inspect(move |_| {
                        if tap_arrivals.fetch_add(1, Ordering::SeqCst) + 1 == 10 {
                            tap_pulled.succeed(());
                        }
                    })
                    .map(Ok::<Value, BoxError>),
            );
            consumers.push(spawn_consume(
                &recorder.coordinator,
                source,
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                None,
            ));
        }
        pulled.wait().await;
        tick().await;
        if cancel {
            consumers[0].abort();
            for _ in 0..300 {
                tokio::task::yield_now().await;
                let pending = lock(&recorder.coordinator.inner.state).pending.len();
                if pending == 10 {
                    break;
                }
            }
        }
        assert_eq!(recorder.output.size(), 0);
        release.succeed(());
        assert!(leading.await.unwrap().is_ok());
        let start = if cancel { 1 } else { 0 };
        for consumer in consumers.into_iter().skip(start) {
            assert!(consumer.await.unwrap().is_ok());
        }
        let batches = recorder.output.take_all();
        let expected_second: Vec<Value> = (start..10).map(|index| event(index as i64)).collect();
        assert_eq!(batches, vec![vec![event(-1)], expected_second]);
    }

    #[tokio::test(start_paused = true)]
    async fn batches_work_accumulated_behind_a_busy_writer_with_cancellation_false() {
        in_time(async {
            run_busy_writer_cancellation(false).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn batches_work_accumulated_behind_a_busy_writer_with_cancellation_true() {
        in_time(async {
            run_busy_writer_cancellation(true).await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_read_while_its_consumer_is_cancelled_does_not_block_the_thread() {
        let recorder = record_batches(None, None);
        let reading = Deferred::<()>::new();
        let (cancelled, wait_cancelled) = std::sync::mpsc::channel::<()>();
        let wait_cancelled = Arc::new(Mutex::new(wait_cancelled));
        // Blocks its thread instead of awaiting: the reader is running when it is aborted.
        let read_on: CanBatchFn = {
            let reading = reading.clone();
            Arc::new(move || {
                let (reading, wait_cancelled) = (reading.clone(), wait_cancelled.clone());
                Box::pin(async move {
                    reading.succeed(());
                    let _ = wait_cancelled.lock().unwrap().recv();
                    Ok(true)
                })
            })
        };
        let (source_held, source_dropped) = oneshot::channel::<()>();
        let source =
            futures::stream::iter([Ok(event(1))]).chain(futures::stream::poll_fn(move |_| {
                let _held = &source_held;
                std::task::Poll::Pending
            }));
        let consumer = spawn_consume(
            &recorder.coordinator,
            Box::pin(source),
            recorder.process.clone(),
            after_bool(false),
            read_on,
            None,
        );
        reading.wait().await;
        consumer.abort();
        assert!(consumer.await.unwrap_err().is_cancelled());
        cancelled.send(()).unwrap();
        assert!(source_dropped.await.is_err());

        let write = recorder.coordinator.barrier(
            async { Ok::<_, BoxError>(()) },
            Some(vec!["single-thread".to_string()]),
        );
        let written = tokio::time::timeout(Duration::from_secs(2), write).await;
        assert!(written.expect("the write hangs").is_ok());
        let inner = &recorder.coordinator.inner;
        assert_eq!(inner.backlog.available_permits(), MAX_QUEUED);
        assert_eq!(recorder.output.size(), 0);
    }

    async fn run_busy_commit_control(waiting_on: &str) {
        let started = Deferred::<()>::new();
        let release = Deferred::<()>::new();
        let first = Arc::new(AtomicBool::new(true));
        let block_started = started.clone();
        let block_release = release.clone();
        let before: BeforeCommit = Arc::new(move || {
            let started = block_started.clone();
            let release = block_release.clone();
            let first = first.clone();
            Box::pin(async move {
                if !first.swap(false, Ordering::SeqCst) {
                    return Ok(());
                }
                started.succeed(());
                release.wait().await;
                Ok(())
            })
        });
        let recorder = record_batches(Some(before), None);
        let leading = spawn_consume(
            &recorder.coordinator,
            values_stream(vec![event(-1)]),
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        started.wait().await;
        recorder
            .coordinator
            .consume(
                values_stream(vec![control()]),
                recorder.process.clone(),
                after_bool(true),
                can_batch_true(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(recorder.output.take_all(), vec![vec![control()]]);

        let pulled = Deferred::<()>::new();
        let backlog = vec![event(0), event(1), event(2)];
        let slow_process_output = recorder.process.clone();
        let slow_process: ProcessFn = Arc::new(move |raw: Value| {
            let process = slow_process_output.clone();
            Box::pin(async move {
                process(raw).await?;
                tokio::time::advance(Duration::from_millis(100)).await;
                Ok(())
            })
        });
        let tap_pulled = pulled.clone();
        let last_backlog = backlog.last().unwrap().clone();
        let source = Box::pin(
            futures::stream::iter(backlog.clone())
                .inspect(move |raw| {
                    if raw == &last_backlog {
                        tap_pulled.succeed(());
                    }
                })
                .map(Ok::<Value, BoxError>),
        );
        let slow = spawn_consume(
            &recorder.coordinator,
            source,
            slow_process,
            after_bool(false),
            can_batch_true(),
            None,
        );
        pulled.wait().await;
        tick().await;
        let writer_free = Deferred::<()>::new();
        let barrier_effect_free = writer_free.clone();
        let thread_ids = if waiting_on == "snapshots" {
            vec!["single-thread".to_string()]
        } else {
            vec!["other-thread".to_string()]
        };
        let coordinator = recorder.coordinator.clone();
        let waiting_on_owned = waiting_on.to_string();
        let write = tokio::spawn(async move {
            coordinator
                .barrier(
                    async move {
                        if waiting_on_owned == "writer" {
                            barrier_effect_free.wait().await;
                        }
                        Ok::<_, BoxError>(())
                    },
                    Some(thread_ids),
                )
                .await
                .unwrap();
        });
        tick().await;
        release.succeed(());
        assert!(leading.await.unwrap().is_ok());
        assert!(slow.await.unwrap().is_ok());
        writer_free.succeed(());
        write.await.unwrap();
        let outputs = recorder.output.take_all();
        if waiting_on != "writer" {
            assert_eq!(outputs, vec![vec![event(-1)], backlog]);
        } else {
            assert_eq!(
                outputs,
                vec![
                    vec![event(-1)],
                    vec![event(0)],
                    vec![event(1)],
                    vec![event(2)]
                ]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn runs_another_streams_control_during_a_busy_commit_none() {
        in_time(async {
            run_busy_commit_control("none").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn runs_another_streams_control_during_a_busy_commit_writer() {
        in_time(async {
            run_busy_commit_control("writer").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn runs_another_streams_control_during_a_busy_commit_snapshots() {
        in_time(async {
            run_busy_commit_control("snapshots").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn splits_a_slow_batch_once_a_waiting_writes_own_snapshot_has_run() {
        in_time(async {
            let started = Deferred::<()>::new();
            let release = Deferred::<()>::new();
            let first = Arc::new(AtomicBool::new(true));
            let block_started = started.clone();
            let block_release = release.clone();
            let before: BeforeCommit = Arc::new(move || {
                let started = block_started.clone();
                let release = block_release.clone();
                let first = first.clone();
                Box::pin(async move {
                    if !first.swap(false, Ordering::SeqCst) {
                        return Ok(());
                    }
                    started.succeed(());
                    release.wait().await;
                    Ok(())
                })
            });
            let recorder = record_batches(Some(before), None);
            let leading = spawn_consume(
                &recorder.coordinator,
                values_stream(vec![event(-1)]),
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                None,
            );
            started.wait().await;
            let own = snapshot("a", "a", "thread-a");
            let others: Vec<Value> = (0..4)
                .map(|index| snapshot(&format!("b{index}"), "b", "thread-b"))
                .collect();
            let all: Vec<Value> = [vec![own.clone()], others.clone()].concat();
            let pulled = Deferred::<()>::new();
            let last_other = others.last().unwrap().clone();
            let tap_pulled = pulled.clone();
            let source = Box::pin(
                futures::stream::iter(all)
                    .inspect(move |raw| {
                        if raw == &last_other {
                            tap_pulled.succeed(());
                        }
                    })
                    .map(Ok::<Value, BoxError>),
            );
            let slow_process_output = recorder.process.clone();
            let slow_process: ProcessFn = Arc::new(move |raw: Value| {
                let process = slow_process_output.clone();
                Box::pin(async move {
                    process(raw).await?;
                    tokio::time::advance(Duration::from_millis(100)).await;
                    Ok(())
                })
            });
            let slow = spawn_consume(
                &recorder.coordinator,
                source,
                slow_process,
                after_bool(false),
                can_batch_true(),
                None,
            );
            pulled.wait().await;
            tick().await;
            let output_for_control = recorder.output.clone();
            let coordinator = recorder.coordinator.clone();
            let write = tokio::spawn(async move {
                coordinator
                    .barrier(
                        async move {
                            output_for_control.offer(vec![control()]);
                            Ok::<_, BoxError>(())
                        },
                        Some(vec!["thread-a".to_string()]),
                    )
                    .await
                    .unwrap();
            });
            tick().await;
            release.succeed(());
            assert!(leading.await.unwrap().is_ok());
            write.await.unwrap();
            assert!(slow.await.unwrap().is_ok());
            assert_eq!(
                recorder.output.take_all(),
                vec![vec![event(-1)], vec![own], vec![control()], others]
            );
        })
        .await;
    }

    async fn run_combines_superseded(keys: &[&str], kept: &[usize]) {
        let (started, release, block) = block_first_commit();
        let recorder = record_batches(Some(block), None);
        let leading = spawn_consume(
            &recorder.coordinator,
            values_stream(vec![event(-1)]),
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        started.wait().await;
        let snapshots: Vec<Value> = keys
            .iter()
            .enumerate()
            .map(|(index, key)| snapshot(key, &format!("{key}:{index}"), "single-thread"))
            .collect();
        let pulled = Deferred::<()>::new();
        let last = snapshots.last().unwrap().clone();
        let tap_pulled = pulled.clone();
        let source = Box::pin(
            futures::stream::iter(snapshots.clone())
                .inspect(move |raw| {
                    if raw == &last {
                        tap_pulled.succeed(());
                    }
                })
                .map(Ok::<Value, BoxError>),
        );
        let consumer = spawn_consume(
            &recorder.coordinator,
            source,
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        pulled.wait().await;
        tick().await;
        release.succeed(());
        assert!(leading.await.unwrap().is_ok());
        assert!(consumer.await.unwrap().is_ok());
        let expected: Vec<Value> = kept.iter().map(|index| snapshots[*index].clone()).collect();
        assert_eq!(recorder.output.take_all(), vec![vec![event(-1)], expected]);
    }

    #[tokio::test(start_paused = true)]
    async fn combines_superseded_snapshots_queued_behind_a_busy_commit_ababa() {
        in_time(async {
            run_combines_superseded(&["a", "b", "a", "b", "a", "b"], &[0, 4, 5]).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn combines_superseded_snapshots_queued_behind_a_busy_commit_ababca() {
        in_time(async {
            run_combines_superseded(&["a", "b", "a", "b", "c", "a", "b"], &[0, 2, 3, 4, 5, 6])
                .await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn makes_streams_wait_to_read_more_once_the_shared_backlog_is_full() {
        in_time(async {
            let (started, release, block) = block_first_commit();
            let recorder = record_batches(Some(block), None);
            let leading = spawn_consume(
                &recorder.coordinator,
                values_stream(vec![event(-1)]),
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                None,
            );
            started.wait().await;
            let arrivals = Arc::new(AtomicUsize::new(0));
            let streams: Vec<Vec<Value>> = (0..5)
                .map(|stream| {
                    (0..64)
                        .map(|n| {
                            snapshot(
                                &format!("{stream}:{n}"),
                                &format!("{stream}:{n}"),
                                "single-thread",
                            )
                        })
                        .collect()
                })
                .collect();
            let mut consumers = Vec::new();
            for snapshots in streams {
                let tap_arrivals = arrivals.clone();
                let source = Box::pin(
                    futures::stream::iter(snapshots)
                        .inspect(move |_| {
                            tap_arrivals.fetch_add(1, Ordering::SeqCst);
                        })
                        .map(Ok::<Value, BoxError>),
                );
                consumers.push(spawn_consume(
                    &recorder.coordinator,
                    source,
                    recorder.process.clone(),
                    after_bool(false),
                    can_batch_true(),
                    None,
                ));
            }
            tick().await;
            assert!(arrivals.load(Ordering::SeqCst) <= 256 + 5);
            release.succeed(());
            assert!(leading.await.unwrap().is_ok());
            for consumer in consumers {
                assert!(consumer.await.unwrap().is_ok());
            }
            let outputs: Vec<Value> = recorder.output.take_all().into_iter().flatten().collect();
            assert_eq!(outputs.len(), 1 + 5 * 64);
        })
        .await;
    }

    async fn run_orders_backlog(starved: bool) {
        let (started, release, block) = block_first_commit();
        let is_viewed: IsViewedFn = Arc::new(|thread_id| thread_id == "focused");
        let recorder = record_batches(Some(block), Some(is_viewed));
        let leading = spawn_consume(
            &recorder.coordinator,
            values_stream(vec![event(-1)]),
            recorder.process.clone(),
            after_bool(false),
            can_batch_true(),
            None,
        );
        started.wait().await;
        let streams = [
            ("subagent", true, false),
            ("main", false, false),
            ("finishing", false, true),
            ("focused", false, false),
        ];
        let pulled = Deferred::<()>::new();
        let arrivals = Arc::new(AtomicUsize::new(0));
        let mut consumers = Vec::new();
        for (name, delegated, finishing) in streams {
            let mut values = vec![snapshot(name, name, name)];
            if finishing {
                values.push(control());
            }
            let tap_pulled = pulled.clone();
            let tap_arrivals = arrivals.clone();
            let source = Box::pin(concat_streams(
                Box::pin(
                    futures::stream::iter(values)
                        .inspect(move |_| {
                            if tap_arrivals.fetch_add(1, Ordering::SeqCst) + 1 == 5 {
                                tap_pulled.succeed(());
                            }
                        })
                        .map(Ok::<Value, BoxError>),
                ),
                never_stream(),
            ));
            consumers.push(spawn_consume(
                &recorder.coordinator,
                source,
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                Some(StreamPriority {
                    thread_id: name.to_string(),
                    delegated,
                }),
            ));
        }
        pulled.wait().await;
        tick().await;
        if starved {
            tokio::time::advance(Duration::from_secs(30)).await;
        }
        release.succeed(());
        assert!(leading.await.unwrap().is_ok());
        let outputs = recorder.output.take_n(3).await;
        for consumer in consumers {
            consumer.abort();
        }
        let order = if starved {
            ["focused", "finishing", "subagent", "main"]
        } else {
            ["focused", "finishing", "main", "subagent"]
        };
        let expected_snapshots: Vec<Value> = order
            .iter()
            .map(|name| snapshot(name, name, name))
            .collect();
        assert_eq!(
            outputs,
            vec![vec![event(-1)], expected_snapshots, vec![control()]]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn orders_a_backlog_by_focus_thread_kind_and_a_finishing_control_starved_false() {
        in_time(async {
            run_orders_backlog(false).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn orders_a_backlog_by_focus_thread_kind_and_a_finishing_control_starved_true() {
        in_time(async {
            run_orders_backlog(true).await;
        })
        .await;
    }

    async fn run_flushes_prefix(mode: &str) {
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let coordinator = ProviderCommitBatch::new(Arc::new(|work| work()), true, None, None);
        let source: BoxStream<'static, Result<Value, BoxError>> = if mode == "failure" {
            Box::pin(
                values_stream(vec![event(1), event(2)])
                    .chain(futures::stream::once(async { Err(err("provider failed")) })),
            )
        } else {
            values_stream(vec![event(1), control(), event(2)])
        };
        let result = coordinator
            .consume(
                source,
                collect_process(seen.clone()),
                after_bool(mode == "stop"),
                can_batch_true(),
                None,
            )
            .await;
        assert_eq!(
            *seen.lock().unwrap(),
            if mode == "failure" {
                vec![event(1), event(2)]
            } else {
                vec![event(1), control()]
            }
        );
        assert_eq!(result.is_err(), mode == "failure");
        assert_eq!(
            coordinator
                .barrier(
                    async { Ok::<_, BoxError>("still available".to_string()) },
                    None
                )
                .await
                .unwrap(),
            "still available"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_the_prefix_and_respects_a_source_failure_barrier() {
        in_time(async {
            run_flushes_prefix("failure").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_the_prefix_and_respects_a_source_stop_barrier() {
        in_time(async {
            run_flushes_prefix("stop").await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn does_not_force_a_separate_commit_for_every_consumer_that_ends() {
        in_time(async {
            let pulled = Deferred::<()>::new();
            let arrivals = Arc::new(AtomicUsize::new(0));
            let recorder = record_batches(None, None);
            let mut consumers = Vec::new();
            for index in 0..10 {
                let tap_pulled = pulled.clone();
                let tap_arrivals = arrivals.clone();
                let source = Box::pin(
                    futures::stream::iter(vec![event(index)])
                        .inspect(move |_| {
                            if tap_arrivals.fetch_add(1, Ordering::SeqCst) + 1 == 10 {
                                tap_pulled.succeed(());
                            }
                        })
                        .map(Ok::<Value, BoxError>),
                );
                consumers.push(spawn_consume(
                    &recorder.coordinator,
                    source,
                    recorder.process.clone(),
                    after_bool(false),
                    can_batch_true(),
                    None,
                ));
            }
            pulled.wait().await;
            tick().await;
            recorder
                .coordinator
                .barrier(async { Ok::<_, BoxError>(()) }, None)
                .await
                .unwrap();
            for consumer in consumers {
                assert!(consumer.await.unwrap().is_ok());
            }
            let lengths: Vec<usize> = recorder
                .output
                .take_all()
                .into_iter()
                .map(|batch| batch.len())
                .collect();
            assert_eq!(lengths, vec![10]);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn settles_calls_made_after_the_coordinators_scope_closes() {
        in_time(async {
            let coordinator = ProviderCommitBatch::new(Arc::new(|work| work()), true, None, None);
            coordinator.inner.shutdown();
            let result = coordinator
                .barrier(
                    async { Err::<(), BoxError>(err("must not execute after shutdown")) },
                    None,
                )
                .await;
            let error = result.expect_err("expected failure");
            assert!(error.downcast_ref::<InterruptError>().is_some());
        })
        .await;
    }

    /// Behind a busy commit, a stream that ended or failed goes before one that was there first.
    #[tokio::test(start_paused = true)]
    async fn ranks_a_stream_that_ended_or_failed_as_finishing() {
        in_time(async {
            for fails in [false, true] {
                let (started, release, block) = block_first_commit();
                let recorder = record_batches(Some(block), None);
                let consume = |source| {
                    spawn_consume(
                        &recorder.coordinator,
                        source,
                        recorder.process.clone(),
                        after_bool(false),
                        can_batch_true(),
                        None,
                    )
                };
                let leading = consume(values_stream(vec![event(-1)]));
                started.wait().await;
                let open = consume(concat_streams(
                    values_stream(vec![event(1)]),
                    never_stream(),
                ));
                tick().await;
                let last = futures::stream::iter(fails.then(|| Err(err("provider failed"))));
                let ending = consume(concat_streams(
                    values_stream(vec![event(2)]),
                    Box::pin(last),
                ));
                tick().await;
                release.succeed(());
                assert!(leading.await.unwrap().is_ok());
                let outputs = recorder.output.take_n(2).await;
                assert_eq!(outputs, vec![vec![event(-1)], vec![event(2), event(1)]]);
                assert_eq!(ending.await.unwrap().is_err(), fails);
                open.abort();
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn reads_nothing_after_a_source_failure() {
        in_time(async {
            let (started, release, block) = block_first_commit();
            let recorder = record_batches(Some(block), None);
            let read_on = Arc::new(AtomicBool::new(false));
            let reads = read_on.clone();
            let failure = futures::stream::iter([Err(err("provider failed"))]);
            let rest = futures::stream::iter([event(2)]).map(move |event| {
                reads.store(true, Ordering::SeqCst);
                Ok(event)
            });
            let consumer = spawn_consume(
                &recorder.coordinator,
                Box::pin(values_stream(vec![event(1)]).chain(failure).chain(rest)),
                recorder.process.clone(),
                after_bool(false),
                can_batch_true(),
                None,
            );
            started.wait().await;
            tick().await;
            release.succeed(());
            let error = consumer.await.unwrap().unwrap_err();
            assert_eq!(error.to_string(), "provider failed");
            assert!(!read_on.load(Ordering::SeqCst));
            assert_eq!(recorder.output.take_all(), vec![vec![event(1)]]);
        })
        .await;
    }

    /// The replaced snapshot's reply is read first, so its stream ends with the batch error, not
    /// with the raw failure of the snapshot that replaced it.
    #[tokio::test(start_paused = true)]
    async fn a_replaced_snapshot_fails_with_the_batch_error() {
        in_time(async {
            for (snapshots, is_batch_error) in [(1, false), (2, true)] {
                let (started, release, block) = block_first_commit();
                let recorder = record_batches(Some(block), None);
                let consume = |events: Vec<Value>, process: ProcessFn| {
                    spawn_consume(
                        &recorder.coordinator,
                        values_stream(events),
                        process,
                        after_bool(false),
                        can_batch_true(),
                        None,
                    )
                };
                let leading = consume(vec![event(-1)], recorder.process.clone());
                started.wait().await;
                let failing: ProcessFn = Arc::new(|_| {
                    let raw: BoxError = Arc::new(std::io::Error::other("invalid update"));
                    Box::pin(async move { Err(raw) })
                });
                let consumer = consume(vec![event(1); snapshots], failing);
                tick().await;
                release.succeed(());
                assert!(leading.await.unwrap().is_ok());
                let error = consumer.await.unwrap().unwrap_err();
                assert_eq!(is_commit_batch_error(&*error), is_batch_error);
                assert_eq!(error.to_string(), "invalid update");
            }
        })
        .await;
    }

    #[test]
    fn reads_the_switch_like_effects_boolean_config() {
        for (value, expected) in [
            (None, true),
            (Some(""), true),
            (Some("true"), true),
            (Some("yes"), true),
            (Some("on"), true),
            (Some("1"), true),
            (Some("y"), true),
            (Some("false"), false),
            (Some("no"), false),
            (Some("off"), false),
            (Some("0"), false),
            (Some("n"), false),
        ] {
            assert_eq!(parse_enabled_env(value), Ok(expected), "{value:?}");
        }
        for value in ["flase", "t", "f", "TRUE", "No", " true", " ", "2"] {
            let error = parse_enabled_env(Some(value)).unwrap_err();
            let expected =
                format!("Invalid boolean value for ORTRES_PROVIDER_COMMIT_BATCHING: '{value}'");
            assert_eq!(error.to_string(), expected);
        }
    }
}
